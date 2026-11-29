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
/// The days' supply a fill may say; another is none.
const SUPPLY_DAYS: std::ops::RangeInclusive<i64> = 1..=3650;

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
    /// The sources it came from ([`source_of`]), one per provenance.
    sources: Vec<String>,
    /// A dispense, not a fill only a claim tells of.
    dispense: bool,
}

struct Prescription<'a> {
    record: String,
    date: Option<String>,
    v: Map<String, Value>,
    prescriber: Option<String>,
    valid: (Option<i64>, Option<i64>),
    refills_allowed: Option<u64>,
    /// Each provenance's resource: its source and `Type/id`.
    refs: Vec<(String, String)>,
    identifiers: Vec<String>,
    fills: Vec<&'a str>,
    used_by: Option<&'static str>,
    /// A request a fill contains: its record is the fill's.
    contained: bool,
}

/// A provenance's source: its CLI, organization and FHIR base.
fn source_key(s: &pk_med_records::dto::ProvenanceSource) -> String {
    format!(
        "{}|{}|{}",
        s.cli.as_deref().unwrap_or(""),
        s.organization_id.as_deref().unwrap_or(""),
        s.fhir_base.as_deref().unwrap_or("")
    )
}

/// A record's sources, one per provenance.
fn source_of(r: &Record) -> Vec<String> {
    r.provenance.iter().map(|p| source_key(&p.source)).collect()
}

/// A fill's days' supply, when it is one a fill can have.
fn supply(v: Option<&Value>) -> Option<i64> {
    int(v).filter(|d| SUPPLY_DAYS.contains(d))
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
        Regex::new(r"(?i)\b(\d{1,3}(?:,\d{3})+|\d+(?:\.\d+)?)\s*((?:mcg|mg|g|ml|units?)\b|%)")
            .unwrap()
    });
    let c = RE.captures(product)?;
    Some(format!("{} {}", c[1].replace(',', ""), c[2].to_lowercase()))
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
    // A claim joins one line: the first that has a dispense of its day, else
    // the first it matches, so its money and supply count once.
    let mut line_of: BTreeMap<&str, &str> = BTreeMap::new();
    for dispensed in [true, false] {
        for (line, cs) in &claims {
            for c in cs.iter().filter(|c| c.dispensed == dispensed) {
                line_of.entry(c.claim.as_str()).or_insert(line.as_str());
            }
        }
    }
    let mut medicines: Vec<(String, String, Value)> = Vec::new();
    for (line, records) in &lines {
        let line_claims: Vec<&crate::fills::LineClaim> = claims
            .get(line)
            .into_iter()
            .flatten()
            .filter(|c| line_of.get(c.claim.as_str()) == Some(&line.as_str()))
            .collect();
        let v = medicine(line, records, &line_claims, &by_id, private);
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
    line_claims: &[&crate::fills::LineClaim],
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

    // The claims of each day a dispense of the line has: each joins one
    // dispense of its day, in order.
    let mut claims_of_day: BTreeMap<&str, std::collections::VecDeque<&Record>> = BTreeMap::new();
    let mut fills: Vec<Fill> = Vec::new();
    for c in line_claims {
        let Some(claim) = by_id.get(c.claim.as_str()) else {
            continue;
        };
        if day(&c.date).is_none() {
            continue;
        }
        if c.dispensed {
            claims_of_day
                .entry(c.date.as_str())
                .or_default()
                .push_back(claim);
        } else {
            fills.push(claim_fill(claim, &c.date));
        }
    }
    let mut dispenses: Vec<&&Record> = records.iter().filter(|r| gave_fill(r)).collect();
    dispenses.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    for r in dispenses {
        // A fill with no whole day is none the numbers can count.
        let Some(date) = r.date.as_deref().and_then(|d| d.get(..10)) else {
            continue;
        };
        if day(date).is_none() {
            continue;
        }
        let claim = claims_of_day.get_mut(date).and_then(|q| q.pop_front());
        fills.push(dispense_fill(r, date, claim));
    }
    // A claim left over on a day (a second payer's of the same fill) is the
    // day's last dispense's too: its privacy counts, its money does not.
    for (date, rest) in claims_of_day.iter().filter(|(_, q)| !q.is_empty()) {
        let last = fills
            .iter_mut()
            .rev()
            .find(|f| f.date == *date && f.dispense);
        match last {
            Some(f) => {
                f.v["also_claims"] = json!(rest.iter().map(|c| c.id.as_str()).collect::<Vec<_>>())
            }
            None => fills.extend(rest.iter().map(|c| claim_fill(c, date))),
        }
    }
    fills.sort_by(|a, b| a.date.cmp(&b.date).then(a.record.cmp(b.record)));

    let mut prescriptions = prescriptions_of(records, &fills);
    assign(&mut prescriptions, &fills);

    // A fill is private when its record or the claim it is joined with is;
    // a prescription when its record is, or the fill that contains it.
    let private_fills: BTreeSet<&str> = fills
        .iter()
        .filter(|f| {
            let more = f.v["also_claims"].as_array().into_iter().flatten();
            let mut claims = f.v["claim"]
                .as_str()
                .into_iter()
                .chain(more.filter_map(Value::as_str));
            private.contains(f.record) || claims.any(|c| private.contains(c))
        })
        .map(|f| f.record)
        .collect();
    let hidden = |id: &str| private.contains(id) || private_fills.contains(id);
    let open_records: Vec<&&Record> = records.iter().filter(|r| !hidden(&r.id)).collect();
    let open_name = open_records
        .iter()
        .max_by(|a, b| a.date.cmp(&b.date))
        .map(|r| r.display.clone());
    let rx_private = |p: &Prescription| {
        private.contains(&p.record) || (p.contained && private_fills.contains(p.record.as_str()))
    };
    let counts = |fills: &[&str], allowed: Option<u64>| {
        let used = fills.len().saturating_sub(1) as u64;
        let mut v = Map::new();
        v.insert("refills_used".into(), json!(used));
        if let Some(a) = allowed {
            v.insert("refills_left".into(), json!(a.saturating_sub(used)));
        }
        v
    };
    for p in &mut prescriptions {
        p.v.insert("record".into(), json!(p.record));
        if let Some(d) = &p.date {
            p.v.insert("date".into(), json!(d));
        }
        p.v.insert("fills".into(), json!(p.fills));
        p.v.extend(counts(&p.fills, p.refills_allowed));
        if let Some(u) = p.used_by {
            p.v.insert("used_by".into(), json!(u));
        }
        // A contained one is private with the fill that carries it, whose
        // claim private.json may name instead of it.
        if rx_private(p) {
            p.v.insert("private".into(), json!(true));
        }
        // Without its private fills, for an answer about the household.
        if p.fills.iter().any(|f| private_fills.contains(f)) {
            let open: Vec<&str> = p
                .fills
                .iter()
                .copied()
                .filter(|f| !private_fills.contains(f))
                .collect();
            let mut o = counts(&open, p.refills_allowed);
            o.insert("fills".into(), json!(open));
            p.v.insert("open".into(), Value::Object(o));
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

    for f in &mut fills {
        if private_fills.contains(f.record) {
            f.v["private"] = json!(true);
        }
    }
    let all: Vec<&Fill> = fills.iter().collect();
    let open: Vec<&Fill> = fills
        .iter()
        .filter(|f| !private_fills.contains(f.record))
        .collect();
    let all_rx: Vec<RxCount> = prescriptions
        .iter()
        .map(|p| (p.refills_allowed, p.fills.clone()))
        .collect();
    let open_rx: Vec<RxCount> = prescriptions
        .iter()
        .filter(|p| !rx_private(p))
        .map(|p| {
            let fills = p
                .fills
                .iter()
                .copied()
                .filter(|f| !private_fills.contains(f))
                .collect();
            (p.refills_allowed, fills)
        })
        .collect();
    let mut derived = numbers(&all, &all_rx);
    let gaps_all = gaps(&all);
    if !gaps_all.is_empty() {
        derived.insert("gaps".into(), json!(gaps_all));
    }
    // The same of what an answer about the household may show.
    let mut o = numbers(&open, &open_rx);
    // Gaps and changes between two open fills that are next to each other:
    // pairing fills across a hidden one would tell of a gap that was not.
    let names_none = |v: &Value| {
        ["after", "before"]
            .iter()
            .all(|k| v[*k].as_str().is_none_or(|id| !private_fills.contains(id)))
    };
    let gaps_open: Vec<Value> = gaps_all.iter().filter(|g| names_none(g)).cloned().collect();
    if !gaps_open.is_empty() {
        o.insert("gaps".into(), json!(gaps_open));
    }
    let changes_all = changes(&all);
    let changes_open: Vec<Value> = changes_all
        .iter()
        .filter(|c| names_none(c))
        .cloned()
        .collect();
    if !changes_open.is_empty() {
        o.insert("changes".into(), json!(changes_open));
    }
    if open_name.as_deref().is_some_and(|n| n != name) {
        o.insert("name".into(), json!(open_name));
    }
    if !derived.is_empty() || !o.is_empty() {
        derived.insert("open".into(), Value::Object(o));
    }
    // Newest first, by date then record.
    prescriptions.sort_by(|a, b| b.date.cmp(&a.date).then(b.record.cmp(&a.record)));
    // Private whole: one of its own records is, or something of it is
    // private and none of its medication records is open.
    let any_private = !private_fills.is_empty() || records.iter().any(|r| private.contains(&r.id));
    let whole =
        own.iter().any(|r| private.contains(*r)) || (any_private && open_records.is_empty());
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
    if !changes_all.is_empty() {
        out["changes"] = json!(changes_all);
    }
    if whole {
        out["private"] = json!(true);
    }
    out
}

/// A prescription as the numbers count it: its refills allowed and the
/// fills counted toward it.
type RxCount<'a> = (Option<u64>, Vec<&'a str>);

fn claim_fill<'a>(claim: &'a Record, date: &str) -> Fill<'a> {
    let mut v = json!({"record": claim.id, "date": date, "from_claim": true, "claim": claim.id});
    let mut f = Fill {
        record: &claim.id,
        date: date.to_string(),
        day: day(date).unwrap_or(0),
        v: Value::Null,
        days_supply: supply(claim.fields.get("days_supply")),
        product: crate::private::dispensed(claim).map(str::to_string),
        ndc: crate::fills::claim_ndc(claim),
        brand: None,
        paid: None,
        prescriber: text(claim, "prescriber").map(str::to_string),
        names: None,
        contained: None,
        sources: source_of(claim),
        dispense: false,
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
    for k in ["pharmacy", "quantity"] {
        if let Some(x) = r.fields.get(k) {
            v[k] = x.clone();
        }
    }
    // As eleven digits when it reads as an NDC, so fills compare.
    if let Some(n) = text(r, "ndc") {
        v["ndc"] = json!(crate::fills::ndc(n).unwrap_or_else(|| n.to_string()));
    }
    let days_supply = supply(r.fields.get("days_supply"));
    if let Some(d) = days_supply {
        v["days_supply"] = json!(d);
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
        days_supply,
        product,
        ndc: text(r, "ndc").and_then(crate::fills::ndc),
        brand: None,
        paid,
        prescriber,
        names,
        contained,
        sources: source_of(r),
        dispense: true,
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
            refs: r
                .provenance
                .iter()
                .filter_map(|p| {
                    let s = p.source_resource.as_ref()?;
                    Some((
                        source_key(&p.source),
                        format!("{}/{}", s.resource_type, s.id),
                    ))
                })
                .collect(),
            identifiers: strings(r.fields.get("identifiers")),
            fills: Vec::new(),
            used_by: None,
            contained: false,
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
            refs: Vec::new(),
            identifiers: ids,
            fills: Vec::new(),
            used_by: None,
            contained: true,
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
            // An id is one server's: the request must be of the fill's
            // source, and an absolute reference of its FHIR base.
            let by_ref = f.names.as_deref().is_some_and(|n| {
                p.refs.iter().any(|(source, id)| {
                    let base = source
                        .rsplit('|')
                        .next()
                        .unwrap_or("")
                        .trim_end_matches('/');
                    f.sources.contains(source)
                        && (n == id
                            || (!base.is_empty()
                                && n.trim_end_matches('/') == format!("{base}/{id}")))
                })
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
fn numbers(fills: &[&Fill], prescriptions: &[RxCount]) -> Map<String, Value> {
    let mut out = Map::new();
    let newest = fills.last();
    if let Some((f, ro)) = newest.and_then(|f| Some((f, runs_out(f)?))) {
        out.insert("runs_out".into(), json!(iso(ro)));
        // The newest fill's prescription: none left means a new one.
        let with_fill = prescriptions
            .iter()
            .find(|(_, fills)| fills.contains(&f.record));
        let none_left = with_fill.is_some_and(|(allowed, fills)| {
            allowed.is_some_and(|a| a <= fills.len().saturating_sub(1) as u64)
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
        // Only eleven digits say where the labeler ends.
        let labeler = |f: &Fill| {
            f.ndc
                .as_deref()
                .filter(|n| n.len() == 11)
                .and_then(|n| n.get(..9))
                .map(str::to_string)
        };
        // One NDC is one product, whatever words a claim gives it.
        let same_ndc = a.ndc.is_some() && a.ndc == b.ndc;
        let texts_differ = !same_ndc
            && product_of(a).is_some()
            && product_of(b).is_some()
            && product_of(a) != product_of(b);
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

    fn record(idx: &PersonIndex, id: &str) -> Record {
        idx.records.iter().find(|r| r.id == id).unwrap().clone()
    }

    /// A request and its first fill, alone.
    fn two() -> PersonIndex {
        let mut idx = idx();
        idx.records
            .retain(|r| r.id == "r_prescriptionaaaaaaa" || r.id == "r_fillfirstaaaaaaaaaa");
        idx
    }

    fn med(idx: &PersonIndex, private: &[&str]) -> Value {
        let private = private.iter().map(|s| s.to_string()).collect();
        build("p_robinaaaaaaaaaaaaaaa", idx, &private)["medicines"][0].clone()
    }

    /// A private fill counts toward neither the household's refills nor its
    /// next refill: with one refill allowed and a private second fill, the
    /// household still has one left.
    #[test]
    fn the_households_numbers_leave_private_fills_out() {
        let mut idx = two();
        for r in &mut idx.records {
            if r.id == "r_prescriptionaaaaaaa" {
                r.fields["refills_allowed"] = json!(1);
            }
        }
        let mut second = record(&idx, "r_fillfirstaaaaaaaaaa");
        second.id = "r_fillsecondaaaaaaaaa".into();
        second.date = Some("2024-02-05".into());
        idx.records.push(second);
        let m = med(&idx, &["r_fillsecondaaaaaaaaa"]);
        let rx = &m["prescriptions"][0];
        assert_eq!(
            (&rx["refills_used"], &rx["refills_left"]),
            (&json!(1), &json!(0))
        );
        assert_eq!(
            rx["open"],
            json!({"fills": ["r_fillfirstaaaaaaaaaa"], "refills_used": 0, "refills_left": 1})
        );
        assert!(m["derived"].get("next_refill").is_none(), "{m}");
        let open = &m["derived"]["open"];
        assert_eq!(
            (&open["runs_out"], &open["next_refill"]),
            (&json!("2024-02-05"), &json!("2024-01-29"))
        );
        assert!(m.get("private").is_none());
    }

    /// A medicine with a private record of its own is private whole, and so
    /// is one whose every fill is private and that has no record of its own.
    #[test]
    fn a_medicine_with_a_private_record_is_private_whole() {
        assert_eq!(med(&two(), &["r_prescriptionaaaaaaa"])["private"], true);
        let mut only = two();
        only.records.retain(|r| r.id == "r_fillfirstaaaaaaaaaa");
        assert!(med(&only, &[]).get("private").is_none());
        assert_eq!(med(&only, &["r_fillfirstaaaaaaaaaa"])["private"], true);
    }

    /// A days' supply no fill can have, and a fill with no whole day, give
    /// nothing to work out.
    #[test]
    fn an_impossible_supply_or_a_partial_day_is_left_out() {
        for bad in [json!(-5), json!(1e30), json!(0)] {
            let mut idx = two();
            for r in &mut idx.records {
                if r.id == "r_fillfirstaaaaaaaaaa" {
                    r.fields["days_supply"] = bad.clone();
                }
            }
            let m = med(&idx, &[]);
            assert!(m["derived"].get("runs_out").is_none(), "{bad}: {m}");
            assert!(m["fills"][0].get("days_supply").is_none(), "{bad}: {m}");
        }
        let mut idx = two();
        for r in &mut idx.records {
            if r.id == "r_fillfirstaaaaaaaaaa" {
                r.date = Some("2024-01".into());
            }
        }
        assert_eq!(med(&idx, &[])["fills"], json!([]));
    }

    /// A claim of a day joins one dispense of that day, not each.
    #[test]
    fn a_claim_pays_one_fill_of_its_day() {
        let mut idx = two();
        let mut claim = record(&super::tests::idx(), "r_claimfillaaaaaaaaaa");
        claim.date = Some("2024-01-06".into());
        idx.records.push(claim);
        let mut twin = record(&idx, "r_fillfirstaaaaaaaaaa");
        twin.id = "r_filltwinaaaaaaaaaaa".into();
        for k in ["paid", "plan_paid"] {
            twin.fields.remove(k);
        }
        idx.records.push(twin);
        let m = med(&idx, &[]);
        let joined: Vec<&Value> = m["fills"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f.get("claim").is_some())
            .collect();
        assert_eq!(joined.len(), 1, "{m}");
        assert_eq!(
            m["fills"].as_array().unwrap().len(),
            2,
            "no claim fill of its own: {m}"
        );
    }

    /// A fill that names no request counts toward its prescriber's whose
    /// period holds it; one that names another source's request does not
    /// count toward this source's of the same id.
    #[test]
    fn a_fill_counts_by_prescriber_and_period_and_names_within_its_source() {
        let mut idx = two();
        for r in &mut idx.records {
            if r.id == "r_fillfirstaaaaaaaaaa" {
                r.fields.remove("prescription_ref");
                r.fields
                    .insert("prescriber".into(), json!("Example Prescriber"));
            }
        }
        let rx = &med(&idx, &[])["prescriptions"][0];
        assert_eq!(
            (&rx["used_by"], &rx["fills"]),
            (
                &json!("drug_prescriber_period"),
                &json!(["r_fillfirstaaaaaaaaaa"])
            )
        );
        let mut idx = two();
        for r in &mut idx.records {
            if r.id == "r_fillfirstaaaaaaaaaa" {
                r.provenance[0].source.organization_id = Some("south".into());
            }
        }
        let rx = &med(&idx, &[])["prescriptions"][0];
        assert_eq!(rx["fills"], json!([]), "{rx}");
    }

    #[test]
    fn a_strength_is_read_as_printed() {
        for (text, want) in [
            ("Examplomycin 10 mg tablet", Some("10 mg")),
            ("Examplecort 1% cream", Some("1 %")),
            ("Examplecort 2.5 % cream", Some("2.5 %")),
            ("Examplin 1,000 units", Some("1000 units")),
            ("Examplol 0.5MG", Some("0.5 mg")),
            ("Example gel", None),
        ] {
            assert_eq!(strength(text).as_deref(), want, "{text}");
        }
    }

    /// One NDC in two layouts is one product.
    #[test]
    fn an_ndc_in_another_layout_is_no_change() {
        let mut idx = idx();
        idx.records.retain(|r| r.id != "r_fillcontainedaaaaaa");
        for r in &mut idx.records {
            if r.id == "r_fillfirstaaaaaaaaaa" {
                r.fields["ndc"] = json!("0000-0001-01");
                r.fields["product"] = json!("Examplomycin 20 mg tablet");
            }
        }
        let m = med(&idx, &[]);
        assert!(m.get("changes").is_none(), "{m}");
    }

    fn edit(idx: &mut PersonIndex, id: &str, f: impl Fn(&mut Record)) {
        idx.records.iter_mut().filter(|r| r.id == id).for_each(f);
    }

    /// A claim joined to the newest dispense, private: the household's
    /// name is the newest open record's, and with nothing else open of the
    /// line the medicine is private whole.
    #[test]
    fn a_fill_private_by_its_claim_names_nothing_for_the_household() {
        let mut idx = two();
        edit(&mut idx, "r_fillfirstaaaaaaaaaa", |r| {
            r.display = "Examplomycin 20 mg tablet".into()
        });
        let mut claim = record(&super::tests::idx(), "r_claimfillaaaaaaaaaa");
        claim.date = Some("2024-01-06".into());
        idx.records.push(claim);
        let m = med(&idx, &["r_claimfillaaaaaaaaaa"]);
        assert_eq!(m["name"], "Examplomycin 20 mg tablet");
        assert_eq!(
            m["derived"]["open"]["name"], "Examplomycin 10 mg tablet",
            "{m}"
        );
        assert!(m.get("private").is_none());
        idx.records.retain(|r| r.id != "r_prescriptionaaaaaaa");
        assert_eq!(med(&idx, &["r_claimfillaaaaaaaaaa"])["private"], true);
        // A second claim of the day, private, makes the fill private too.
        let mut idx = two();
        for (id, day) in [
            ("r_claimoneaaaaaaaaaaa", "2024-01-06"),
            ("r_claimtwoaaaaaaaaaaa", "2024-01-06"),
        ] {
            let mut c = record(&super::tests::idx(), "r_claimfillaaaaaaaaaa");
            c.id = id.into();
            c.date = Some(day.into());
            idx.records.push(c);
        }
        let m = med(&idx, &["r_claimtwoaaaaaaaaaaa"]);
        let f = &m["fills"].as_array().unwrap()[0];
        assert_eq!(
            (&f["claim"], &f["also_claims"]),
            (
                &json!("r_claimoneaaaaaaaaaaa"),
                &json!(["r_claimtwoaaaaaaaaaaa"])
            ),
            "{m}"
        );
        assert!(m["derived"]["open"].get("runs_out").is_none(), "{m}");
        assert_eq!(m["fills"].as_array().unwrap().len(), 1, "{m}");
    }

    /// Three fills on time with the middle one private: no gap for the
    /// household, which would pair the first with the third.
    #[test]
    fn a_hidden_fill_makes_no_gap() {
        let mut idx = two();
        for (id, day) in [
            ("r_fillmiddleaaaaaaaaa", "2024-02-05"),
            ("r_filllastaaaaaaaaaaa", "2024-03-06"),
        ] {
            let mut f = record(&idx, "r_fillfirstaaaaaaaaaa");
            f.id = id.into();
            f.date = Some(day.into());
            idx.records.push(f);
        }
        let m = med(&idx, &["r_fillmiddleaaaaaaaaa"]);
        assert!(m["derived"].get("gaps").is_none(), "{m}");
        assert!(m["derived"]["open"].get("gaps").is_none(), "{m}");
    }

    /// A request two fills contain, the first private by its claim: the
    /// prescription is marked private, since its record is that fill's.
    #[test]
    fn a_contained_request_is_private_with_its_fill() {
        let mut idx = super::tests::idx();
        idx.records.retain(|r| r.id == "r_fillcontainedaaaaaa");
        let mut later = record(&idx, "r_fillcontainedaaaaaa");
        later.id = "r_filllatercontainsaa".into();
        later.date = Some("2024-04-08".into());
        idx.records.push(later);
        let mut claim = record(&super::tests::idx(), "r_claimfillaaaaaaaaaa");
        claim.date = Some("2024-03-25".into());
        idx.records.push(claim);
        let m = med(&idx, &["r_claimfillaaaaaaaaaa"]);
        let rx = m["prescriptions"].as_array().unwrap();
        assert_eq!(rx.len(), 1, "{m}");
        assert_eq!(
            (&rx[0]["record"], &rx[0]["private"]),
            (&json!("r_fillcontainedaaaaaa"), &json!(true)),
            "{m}"
        );
    }

    /// Nothing private, nothing hidden: a line of a cancelled dispense alone
    /// is not private.
    #[test]
    fn a_line_with_no_fill_is_not_private() {
        let mut idx = super::tests::idx();
        idx.records.retain(|r| r.id == "r_fillcancelledaaaaaa");
        let m = med(&idx, &[]);
        assert!(m.get("private").is_none(), "{m}");
        assert_eq!(m["fills"], json!([]));
    }

    /// A dispense's NDC is eleven digits in the view, as a claim's is.
    #[test]
    fn a_dispense_ndc_is_written_in_eleven_digits() {
        let mut idx = two();
        edit(&mut idx, "r_fillfirstaaaaaaaaaa", |r| {
            r.fields["ndc"] = json!("0000-0001-01");
        });
        assert_eq!(med(&idx, &[])["fills"][0]["ndc"], "00000000101");
    }

    /// A request filed from two sources: a fill of the second names the
    /// second's id.
    #[test]
    fn a_request_of_two_sources_is_named_by_either() {
        let mut idx = two();
        let mut south = idx.records[0].provenance[0].clone();
        south.source.organization_id = Some("south".into());
        if let Some(s) = south.source_resource.as_mut() {
            s.id = "rx-9".into();
        }
        edit(&mut idx, "r_prescriptionaaaaaaa", |r| {
            r.provenance.push(south.clone())
        });
        edit(&mut idx, "r_fillfirstaaaaaaaaaa", |r| {
            r.provenance[0].source.organization_id = Some("south".into());
            r.fields["prescription_ref"] = json!("MedicationRequest/rx-9");
        });
        let rx = &med(&idx, &[])["prescriptions"][0];
        assert_eq!(
            (&rx["used_by"], &rx["fills"]),
            (&json!("request"), &json!(["r_fillfirstaaaaaaaaaa"])),
            "{rx}"
        );
    }

    /// A claim two lines match counts once: on the line with a dispense of
    /// its day, else on the first.
    #[test]
    fn a_claim_two_lines_match_counts_once() {
        let mut idx = two();
        // A second line: the same medicine's name, with no code.
        let mut other = record(&idx, "r_prescriptionaaaaaaa");
        other.id = "r_namedonlyaaaaaaaaaa".into();
        other.code = None;
        idx.records.push(other);
        let mut claim = record(&super::tests::idx(), "r_claimfillaaaaaaaaaa");
        claim.display = "Examplomycin 10 mg tablet · Example Pharmacy".into();
        if let Some(items) = claim.fields["items"].as_array_mut() {
            items[0]["service"]["code"] = json!("000099");
        }
        idx.records.push(claim);
        let v = build("p_robinaaaaaaaaaaaaaaa", &idx, &BTreeSet::new());
        let lines: Vec<&Value> = v["medicines"].as_array().unwrap().iter().collect();
        let with: Vec<&&Value> = lines
            .iter()
            .filter(|m| m["fills"].to_string().contains("r_claimfillaaaaaaaaaa"))
            .collect();
        assert!(lines.len() >= 2, "{v}");
        assert_eq!(with.len(), 1, "{v}");
    }

    /// A claim's words for a fill of the same NDC are no change of product.
    #[test]
    fn the_same_ndc_in_other_words_is_no_change() {
        let mut idx = two();
        edit(&mut idx, "r_fillfirstaaaaaaaaaa", |r| {
            r.fields["ndc"] = json!("00000000101");
            r.fields["product"] = json!("Examplomycin 10 mg tablet, 30 days");
        });
        let mut second = record(&idx, "r_fillfirstaaaaaaaaaa");
        second.id = "r_fillsecondaaaaaaaaa".into();
        second.date = Some("2024-02-05".into());
        second.fields["product"] = json!("Examplomycin 10 mg tablet");
        idx.records.push(second);
        let m = med(&idx, &[]);
        assert!(m.get("changes").is_none(), "{m}");
    }
}
