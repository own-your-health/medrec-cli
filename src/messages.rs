//! A portal's messages: its Communication resources, read as they are
//! (docs/data-contract.md, "Messages"). A message is a record of the person
//! and, where it names its visit, of that visit; nothing else is read from
//! its words.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::import;
use crate::model::{Provenance, Record};
use crate::providers::local;

/// The field of a message that has the id of the visit it names.
pub const VISIT: &str = "visit";

/// The raw file of the Encounter a Communication names (`encounter`; before
/// R4, `context`), by its own server, as [`Record::lists`] keeps it.
pub fn lists(r: &Value, p: &Provenance) -> BTreeMap<String, Vec<String>> {
    if r.get("resourceType").and_then(Value::as_str) != Some("Communication") {
        return BTreeMap::new();
    }
    let reference = ["encounter", "context"]
        .iter()
        .find_map(|k| r.get(*k)?.get("reference")?.as_str());
    let base = p.source.fhir_base.as_deref();
    let file = reference
        .and_then(|t| local(t, base))
        .filter(|(ty, _)| *ty == "Encounter")
        .map(|(ty, id)| format!("{}.json", import::raw_sub_of(ty, id)));
    match (file, p.raw_path.clone()) {
        (Some(file), Some(path)) => BTreeMap::from([(path, vec![file])]),
        _ => BTreeMap::new(),
    }
}

/// Give each message the id of the visit it names, when that visit is
/// filed from its source. An id is of this index, so it is made again on
/// every write of it.
pub fn link(records: &mut [Record]) {
    let mut visits: BTreeMap<String, String> = BTreeMap::new();
    for r in records.iter().filter(|r| r.kind == "encounter") {
        for p in r.provenance.iter().filter_map(|p| p.raw_path.clone()) {
            visits.insert(p, r.id.clone());
        }
    }
    for r in records.iter_mut().filter(|r| r.kind == "message") {
        let mut named: Vec<&String> = Vec::new();
        for (path, files) in &r.lists {
            let dir = import::source_dir_of(path).unwrap_or_default();
            for f in files {
                if let Some(id) = visits.get(&format!("{dir}/{f}")) {
                    if !named.contains(&id) {
                        named.push(id);
                    }
                }
            }
        }
        match named.as_slice() {
            [one] => r.fields.insert(VISIT.into(), json!(one)),
            _ => r.fields.remove(VISIT),
        };
    }
}

/// The visit a message names, by its record id.
pub fn visit(r: &Record) -> Option<&str> {
    (r.kind == "message")
        .then(|| r.fields.get(VISIT)?.as_str())
        .flatten()
}
