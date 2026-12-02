//! A wearable's daily values and sessions (googlehealth's stream): filed in the
//! person's index as kind `wearable`, kept out of everything that shows or
//! judges records ([`crate::about::shown`]), and shown only in their own view,
//! `wearables.json`. Intraday samples are refused at import.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::model::{PersonIndex, Record};

pub const KIND: &str = "wearable";
pub const FILE: &str = "wearables.json";
pub const SCHEMA: &str = "medrec-wearables/v1";

const BASE: &str = "https://github.com/own-your-health/googlehealth-cli/fhir/";
const DAILY: &str = "wearable-daily";
const SESSION: &str = "wearable-session";

/// A wearable record's own fields, beside what any reading has.
pub const FIELDS: &[&str] = &[
    "when",
    "value",
    crate::normalize::COMPONENTS,
    "data_type",
    "civil_date",
    "period",
    "session",
    "note",
];

/// The googlehealth tag a resource carries, if any.
fn tag(r: &Value) -> Option<&str> {
    let tags = r.pointer("/meta/tag")?.as_array()?;
    tags.iter().find_map(|t| {
        let system = t.get("system")?.as_str()?;
        (system == format!("{BASE}tag")).then(|| t.get("code")?.as_str())?
    })
}

/// A daily value or a session of a wearable: filed as kind `wearable`.
pub fn is(r: &Value) -> bool {
    r.get("resourceType").and_then(Value::as_str) == Some("Observation")
        && matches!(tag(r), Some(DAILY | SESSION))
}

/// A wearable's sample of a day (any googlehealth tag other than a daily
/// value or a session): refused at import, never filed.
pub fn intraday(r: &Value) -> bool {
    tag(r).is_some_and(|t| t != DAILY && t != SESSION)
}

fn extension<'a>(r: &'a Value, name: &str) -> Option<&'a Value> {
    let url = format!("{BASE}{name}");
    r.get("extension")?
        .as_array()?
        .iter()
        .find(|e| e.get("url").and_then(Value::as_str) == Some(url.as_str()))
}

/// The fields a wearable adds to a reading's.
pub fn fields(r: &Value, fields: &mut Map<String, Value>) {
    let ext = |name, key| extension(r, name).and_then(|e| e.get(key)).cloned();
    if let Some(t) = ext("data-type", "valueString") {
        fields.insert("data_type".into(), t);
    }
    if let Some(d) = ext("civil-date", "valueDate") {
        fields.insert("civil_date".into(), d);
    }
    if let Some(p) = r.get("effectivePeriod").filter(|p| p.is_object()) {
        fields.insert("period".into(), p.clone());
    }
    fields.insert("session".into(), json!(tag(r) == Some(SESSION)));
    let note = r.pointer("/note/0/text").and_then(Value::as_str);
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        fields.insert("note".into(), json!(n));
    }
    fields.retain(|k, _| FIELDS.contains(&k.as_str()));
}

/// The index without its wearables: for everything but their own view.
pub fn without(mut idx: PersonIndex) -> PersonIndex {
    idx.records.retain(|r| r.kind != KIND);
    idx
}

/// The data types `medrec wearables --type` accepts, as googlehealth names
/// them: each daily value and session it exports.
pub const TYPES: &[&str] = &[
    "sleep",
    "exercise",
    "daily-resting-heart-rate",
    "heart-rate",
    "daily-heart-rate-variability",
    "daily-oxygen-saturation",
    "daily-respiratory-rate",
    "daily-sleep-temperature-derivations",
    "daily-vo2-max",
    "weight",
    "body-fat",
    "steps",
    "distance",
    "floors",
    "active-energy-burned",
    "active-minutes",
    "active-zone-minutes",
    "electrocardiogram",
    "irregular-rhythm-notification",
];

/// What `wearables` is asked: a type, and days from and to (inclusive).
#[derive(Debug, Default, Clone)]
pub struct Ask {
    pub data_type: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

fn str_of<'a>(r: &'a Record, k: &str) -> Option<&'a str> {
    r.fields.get(k).and_then(Value::as_str)
}

/// The view: `series` of daily values, one per data type, and `sessions`.
pub fn build(person: &str, idx: &PersonIndex, ask: &Ask) -> Value {
    let mut series: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
    let mut sessions = Vec::new();
    for r in idx.records.iter().filter(|r| r.kind == KIND) {
        let ty = str_of(r, "data_type").unwrap_or("unknown");
        if ask.data_type.as_deref().is_some_and(|t| t != ty) {
            continue;
        }
        let day = r.date.as_deref().unwrap_or("");
        if ask.since.as_deref().is_some_and(|s| day < s)
            || ask.until.as_deref().is_some_and(|u| day > u)
        {
            continue;
        }
        if r.fields.get("session") == Some(&json!(true)) {
            sessions.push(r);
        } else {
            series.entry(ty.to_string()).or_default().push(r);
        }
    }
    let value = |r: &Record| r.fields.get("value").and_then(|v| v.get("value")).cloned();
    let unit = |r: &Record| {
        r.fields
            .get("value")
            .and_then(|v| v.get("unit"))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let parts = |r: &Record| {
        let list = r
            .fields
            .get(crate::normalize::COMPONENTS)
            .and_then(Value::as_array);
        let named = list.into_iter().flatten().filter_map(|p| {
            let name = p
                .pointer("/code/display")
                .or_else(|| p.pointer("/code/code"))?;
            let v = p.get("value")?;
            Some(json!({"name": name, "value": v.get("value").unwrap_or(v),
                        "unit": v.get("unit").cloned().unwrap_or(Value::Null)}))
        });
        named.collect::<Vec<_>>()
    };
    let key = |r: &&Record| {
        (
            r.date.clone(),
            str_of(r, "when").map(str::to_string),
            r.id.clone(),
        )
    };
    let series: Vec<Value> = series
        .into_iter()
        .map(|(ty, mut rs)| {
            rs.sort_by_key(key);
            let first = rs[0];
            let points: Vec<Value> = rs
                .iter()
                .map(|r| {
                    let mut p = json!({"id": r.id, "date": r.date, "value": value(r)});
                    if let Some(w) = str_of(r, "when").filter(|w| w.len() > 10) {
                        p["time"] = json!(w);
                    }
                    let ps = parts(r);
                    if !ps.is_empty() {
                        p["parts"] = json!(ps);
                    }
                    p
                })
                .collect();
            json!({"type": ty, "code": first.code, "name": first.display,
                   "unit": unit(first), "points": points})
        })
        .collect();
    sessions.sort_by_key(key);
    let sessions: Vec<Value> = sessions
        .iter()
        .map(|r| {
            let period = r.fields.get("period");
            let mut s = json!({
                "id": r.id, "type": str_of(r, "data_type"), "name": r.display,
                "date": r.date, "start": period.and_then(|p| p.get("start")),
                "end": period.and_then(|p| p.get("end")),
                "value": value(r), "unit": unit(r),
            });
            if let Some(n) = str_of(r, "note") {
                s["note"] = json!(n);
            }
            let ps = parts(r);
            if !ps.is_empty() {
                s["parts"] = json!(ps);
            }
            s
        })
        .collect();
    json!({"schema": SCHEMA, "person": person, "series": series, "sessions": sessions})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_says_wearable_or_intraday() {
        let tagged = |code: &str| {
            json!({"resourceType": "Observation",
                   "meta": {"tag": [{"system": format!("{BASE}tag"), "code": code}]}})
        };
        assert!(is(&tagged(DAILY)) && is(&tagged(SESSION)));
        assert!(!intraday(&tagged(DAILY)) && !intraday(&tagged(SESSION)));
        assert!(intraday(&tagged("wearable-intraday")) && !is(&tagged("wearable-intraday")));
        let plain = json!({"resourceType": "Observation"});
        assert!(!is(&plain) && !intraday(&plain));
    }
}
