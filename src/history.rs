//! The history of a person's data updates (0.9.19): what each write added,
//! changed and removed among their records and papers, and what that moved
//! in their views (a bill settled, a record current or no longer, a result
//! flagged, a share owed at a visit).
//!
//! Views are made again from the folder's files, and the states a history
//! tells of are gone, so medrec keeps the history in the person's folder:
//! `<Person>/changes/YYYY-MM.json` (`medrec-changes/v1`), one file a month,
//! and `<Person>/changes/state.json`, what the last pass saw, which the next
//! one compares with. Each views pass of a person whose views are made again
//! compares, adds an entry when anything differs, and writes both before the
//! views. The views give the 18 newest months, with `open` on each entry:
//! its counts and derived lines without the ids private now.
//!
//! An entry names ids and field names, never a value.

use crate::folder::Folder;
use crate::hash::md5_hex;
use crate::model::{Person, PersonIndex, Record};
use crate::standing::Standings;
use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

pub const SCHEMA: &str = "medrec-changes/v1";
pub const INDEX_SCHEMA: &str = "medrec-changes-index/v1";
const STATE_SCHEMA: &str = "medrec-changes-state/v1";
/// The person's directory of history files.
pub const DIR: &str = "changes";
const STATE: &str = "state.json";
/// The views' month index.
pub const FILE: &str = "changes.json";
/// The months kept and shown.
pub const MONTHS: usize = 18;

/// Who made a write: set by the command, read by the views pass it ends in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct By {
    /// `import`, `reindex`, `upgrade`, `mark` or `edit`.
    pub kind: String,
    /// The CLI an import ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    /// The `household.json` source an import read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The import's run id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import: Option<String>,
    /// An import by the scheduled pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<bool>,
    /// The medrec an upgrade came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// What a backfilled entry was counted from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfilled: Option<String>,
}

impl By {
    pub fn kind(kind: &str) -> By {
        By {
            kind: kind.into(),
            ..By::default()
        }
    }
}

static BY: Mutex<Option<By>> = Mutex::new(None);

/// Say who makes this process's writes. The last word stands.
pub fn set_by(by: By) {
    *BY.lock().unwrap_or_else(|e| e.into_inner()) = Some(by);
}

/// Change who makes this process's writes, from what was said.
pub fn update_by(f: impl FnOnce(&mut By)) {
    let mut g = BY.lock().unwrap_or_else(|e| e.into_inner());
    let by = g.get_or_insert_with(|| By::kind("import"));
    f(by);
}

fn by_now() -> By {
    let by = BY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    by.unwrap_or_else(|| By::kind("edit"))
}

/// What one pass saw of a person: each record's and paper's fields by their
/// hashes, and the views' lines the derived ones are told by.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub schema: String,
    pub person: String,
    pub medrec: String,
    pub records: BTreeMap<String, Snap>,
    pub documents: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub derived: Derived,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snap {
    pub kind: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Derived {
    /// The bills settled.
    pub settled: BTreeSet<String>,
    /// The records current, by kind.
    pub current: BTreeMap<String, BTreeSet<String>>,
    /// The results flagged, with the flag's word.
    pub flagged: BTreeMap<String, String>,
    /// The events with a share owed and no bill.
    pub owed: BTreeSet<String>,
}

/// A record's fields that change when it does. Where it came from is not
/// one: each import names its source again.
const UNCOUNTED: &[&str] = &["id", "provenance"];
/// A paper's fields that are medrec's own bookkeeping.
const PAPER_UNCOUNTED: &[&str] = &["id", "filed_at", "minhash", "near_duplicates", "renderings"];

fn hashes(v: &Value, skip: &[&str]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let of = v.as_object().into_iter().flatten();
    for (k, x) in of.filter(|(k, _)| !skip.contains(&k.as_str())) {
        // A record's own fields are named one by one: `fields.<name>`.
        match (k.as_str(), x.as_object()) {
            ("fields", Some(m)) => {
                for (name, y) in m {
                    let hash = md5_hex(y.to_string().as_bytes());
                    out.insert(format!("fields.{name}"), hash);
                }
            }
            _ => {
                out.insert(k.clone(), md5_hex(x.to_string().as_bytes()));
            }
        }
    }
    out
}

/// A result's flag in one word: `high`, `low`, `critical` or `abnormal`.
/// None for a normal one, or one with no flag.
fn flag_of(r: &Record) -> Option<String> {
    let text = r.fields.get("interpretation")?.as_str()?.trim();
    let t = text.to_ascii_lowercase();
    let word = match t.as_str() {
        "" | "n" | "normal" | "within normal limits" | "wnl" => return None,
        "h" | "high" | "above high normal" => "high",
        "l" | "low" | "below low normal" => "low",
        "hh" | "ll" | "critical" | "critical high" | "critical low" | "panic" | "aa" => "critical",
        _ if t.starts_with("critical") => "critical",
        _ if t.starts_with("high") => "high",
        _ if t.starts_with("low") => "low",
        _ => "abnormal",
    };
    Some(word.into())
}

/// What a pass sees of a person, from their index, `bills.json` and
/// standing, on the day `today`.
pub fn snapshot(idx: &PersonIndex, bills: &Value, st: &Standings, today: &str) -> State {
    let mut records = BTreeMap::new();
    let mut flagged = BTreeMap::new();
    for r in idx.records.iter().filter(|r| r.errors.is_empty()) {
        let v = serde_json::to_value(r).unwrap_or(Value::Null);
        records.insert(
            r.id.clone(),
            Snap {
                kind: r.kind.clone(),
                fields: hashes(&v, UNCOUNTED),
            },
        );
        if r.kind == "result" {
            if let Some(f) = flag_of(r) {
                flagged.insert(r.id.clone(), f);
            }
        }
    }
    let in_error: BTreeSet<&str> = st
        .in_error
        .get(crate::standing::DOCUMENT)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let documents = idx
        .documents
        .iter()
        .filter(|d| !in_error.contains(d.id.as_str()))
        .map(|d| {
            let v = serde_json::to_value(d).unwrap_or(Value::Null);
            (d.id.clone(), hashes(&v, PAPER_UNCOUNTED))
        })
        .collect();
    let settled = bills["bills"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, b)| b["settled"] == true)
        .map(|(id, _)| id.clone())
        .collect();
    let owed = bills["not_billed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["you_owe"].as_f64().is_some_and(|o| o > 0.0))
        .filter_map(|n| n["event"].as_str().map(str::to_string))
        .collect();
    let there = |_: &str| true;
    let current = crate::standing::KINDS
        .iter()
        .map(|kind| {
            let lines = st.lists(kind, &there, today).current;
            let ids = lines.into_iter().flat_map(|l| l.records).collect();
            (kind.to_string(), ids)
        })
        .collect();
    State {
        schema: STATE_SCHEMA.into(),
        person: idx.person.clone(),
        medrec: env!("CARGO_PKG_VERSION").into(),
        records,
        documents,
        derived: Derived {
            settled,
            current,
            flagged,
            owed,
        },
    }
}

/// The ids an entry names, added, changed and removed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Items {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ChangedItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<RemovedItem>,
}

impl Items {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedItem {
    pub id: String,
    /// The names of the fields that differ.
    pub fields: Vec<String>,
    /// `new_version` (a source gave it again otherwise), `reread` (medrec
    /// read the files it kept again), `rule` (a new medrec reads it
    /// otherwise) or `edit` (the household's own correction).
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedItem {
    pub id: String,
    /// `in_error` (its source says it was entered in error), `not_served`
    /// (its source no longer gives it) or `gone`.
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// `bill_settled`, `now_current`, `no_longer_current`, `result_flagged`
    /// or `new_share_owed`.
    pub what: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
}

/// So many of each kind: `{added: {kind: n}, changed, removed, derived:
/// {what: {kind: n}}}`, each map absent when empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub added: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub changed: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub removed: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub derived: BTreeMap<String, BTreeMap<String, usize>>,
}

impl Counts {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.changed.is_empty()
            && self.removed.is_empty()
            && self.derived.is_empty()
    }

    pub fn add(&mut self, o: &Counts) {
        let sum = |a: &mut BTreeMap<String, usize>, b: &BTreeMap<String, usize>| {
            for (k, n) in b {
                *a.entry(k.clone()).or_default() += n;
            }
        };
        sum(&mut self.added, &o.added);
        sum(&mut self.changed, &o.changed);
        sum(&mut self.removed, &o.removed);
        for (what, m) in &o.derived {
            sum(self.derived.entry(what.clone()).or_default(), m);
        }
    }
}

/// One write's changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub at: String,
    pub medrec: String,
    pub by: By,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<Items>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<Items>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived: Vec<Line>,
    pub counts: Counts,
    /// The kind of each id the entry names, so the views can count what is
    /// open. Kept in the folder, not in the views.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kinds: BTreeMap<String, String>,
}

/// A month of a person's history, newest entry first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Month {
    pub schema: String,
    pub person: String,
    pub month: String,
    pub entries: Vec<Entry>,
}

/// What changed from `was` to `now`, made by `by` at `at`. None when
/// nothing did.
pub fn entry(
    was: &State,
    now: &State,
    st: &Standings,
    by: &By,
    at: &str,
    today: &str,
) -> Option<Entry> {
    let mut kinds: BTreeMap<String, String> = BTreeMap::new();
    let mut counts = Counts::default();
    let why_changed = match by.kind.as_str() {
        "import" => "new_version",
        "upgrade" => "rule",
        "edit" | "mark" => "edit",
        _ => "reread",
    };
    let in_error = |id: &str| st.in_error.values().any(|ids| ids.iter().any(|i| i == id));
    let gone_why = |id: &str| -> String {
        match () {
            _ if in_error(id) => "in_error".into(),
            _ if by.kind == "import" => "not_served".into(),
            _ => "gone".into(),
        }
    };
    let mut records = Items::default();
    for (id, s) in &now.records {
        kinds.insert(id.clone(), s.kind.clone());
        match was.records.get(id) {
            None => {
                records.added.push(id.clone());
                *counts.added.entry(s.kind.clone()).or_default() += 1;
            }
            Some(w) => {
                let fields = differ(&w.fields, &s.fields);
                if !fields.is_empty() {
                    records.changed.push(ChangedItem {
                        id: id.clone(),
                        fields,
                        why: why_changed.into(),
                    });
                    *counts.changed.entry(s.kind.clone()).or_default() += 1;
                }
            }
        }
    }
    for (id, w) in &was.records {
        if !now.records.contains_key(id) {
            kinds.insert(id.clone(), w.kind.clone());
            records.removed.push(RemovedItem {
                id: id.clone(),
                why: gone_why(id),
            });
            *counts.removed.entry(w.kind.clone()).or_default() += 1;
        }
    }
    let mut documents = Items::default();
    let paper = crate::standing::DOCUMENT;
    for (id, f) in &now.documents {
        kinds.insert(id.clone(), paper.into());
        match was.documents.get(id) {
            None => {
                documents.added.push(id.clone());
                *counts.added.entry(paper.into()).or_default() += 1;
            }
            Some(w) => {
                let fields = differ(w, f);
                if !fields.is_empty() {
                    documents.changed.push(ChangedItem {
                        id: id.clone(),
                        fields,
                        why: why_changed.into(),
                    });
                    *counts.changed.entry(paper.into()).or_default() += 1;
                }
            }
        }
    }
    for id in was
        .documents
        .keys()
        .filter(|id| !now.documents.contains_key(*id))
    {
        kinds.insert(id.clone(), paper.into());
        documents.removed.push(RemovedItem {
            id: id.clone(),
            why: gone_why(id),
        });
        *counts.removed.entry(paper.into()).or_default() += 1;
    }
    let mut derived = Vec::new();
    let mut line = |what: &str, id: &str, kind: &str, why: Option<String>, flag: Option<String>| {
        kinds.insert(id.into(), kind.into());
        *counts
            .derived
            .entry(what.into())
            .or_default()
            .entry(kind.into())
            .or_default() += 1;
        derived.push(Line {
            what: what.into(),
            id: id.into(),
            why,
            flag,
        });
    };
    let (a, b) = (&was.derived, &now.derived);
    for id in b.settled.difference(&a.settled) {
        line("bill_settled", id, paper, None, None);
    }
    let kind_of = |id: &str| -> String {
        let r = now.records.get(id).or_else(|| was.records.get(id));
        r.map_or("unknown".into(), |s| s.kind.clone())
    };
    let empty = BTreeSet::new();
    for kind in crate::standing::KINDS {
        let (then, is) = (
            a.current.get(*kind).unwrap_or(&empty),
            b.current.get(*kind).unwrap_or(&empty),
        );
        for id in is.difference(then) {
            line("now_current", id, kind, None, None);
        }
        for id in then.difference(is) {
            let why = crate::changes::left_current(Some(st), id, today);
            line("no_longer_current", id, kind, Some(why), None);
        }
    }
    for (id, f) in &b.flagged {
        if a.flagged.get(id) != Some(f) {
            line("result_flagged", id, &kind_of(id), None, Some(f.clone()));
        }
    }
    for id in b.owed.difference(&a.owed) {
        line("new_share_owed", id, "event", None, None);
    }
    if records.is_empty() && documents.is_empty() && derived.is_empty() {
        return None;
    }
    Some(Entry {
        id: crate::ids::new("g"),
        at: at.into(),
        medrec: env!("CARGO_PKG_VERSION").into(),
        by: by.clone(),
        records: (!records.is_empty()).then_some(records),
        documents: (!documents.is_empty()).then_some(documents),
        derived,
        counts,
        kinds,
    })
}

fn differ(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<String> {
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    names
        .into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}

fn pretty(v: &impl Serialize) -> String {
    let mut t = serde_json::to_string_pretty(v).unwrap_or_default();
    t.push('\n');
    t
}

fn dir_rel(p: &Person) -> String {
    format!("{}/{DIR}", p.folder)
}

fn month_rel(p: &Person, month: &str) -> String {
    format!("{}/{month}.json", dir_rel(p))
}

/// Whether a name is a month file's, `YYYY-MM.json`.
fn month_of(name: &str) -> Option<&str> {
    let m = name.strip_suffix(".json")?;
    let b = m.as_bytes();
    let shaped = b.len() == 7
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_digit());
    shaped.then_some(m)
}

/// A person's history as the folder holds it.
#[derive(Debug, Clone, Default)]
pub struct Held {
    pub state: Option<State>,
    /// Newest first.
    pub months: Vec<Month>,
    /// The month files older than the months kept.
    pub old: Vec<String>,
}

/// Read a person's history. A file that does not read is an error, named,
/// and nothing of it is written over.
pub fn read(f: &Folder, p: &Person) -> Result<Held, CliError> {
    let store = &f.store;
    let dir = dir_rel(p);
    let state_rel = format!("{dir}/{STATE}");
    let unread = |rel: &str| {
        CliError::Other(format!(
            "{} does not read as medrec's history: move it aside, and the next views pass starts the history again",
            store.display_path(rel)
        ))
    };
    let state = match store.read_text(&state_rel)? {
        Some(t) => {
            let s: State = serde_json::from_str(&t).map_err(|_| unread(&state_rel))?;
            if s.schema != STATE_SCHEMA || s.person != p.id {
                return Err(unread(&state_rel));
            }
            Some(s)
        }
        None => None,
    };
    let mut names: Vec<String> = match store.list_here(&dir) {
        Ok(entries) => entries
            .into_iter()
            .filter_map(|e| {
                let name = e.rel.rsplit('/').next()?.to_string();
                month_of(&name).map(str::to_string)
            })
            .collect(),
        Err(CliError::NotFound(_)) => Vec::new(),
        Err(e) => return Err(e),
    };
    names.sort_by(|a, b| b.cmp(a));
    names.dedup();
    let old = names
        .split_off(names.len().min(MONTHS))
        .into_iter()
        .map(|m| month_rel(p, &m))
        .collect();
    let mut months = Vec::new();
    for m in names {
        let rel = month_rel(p, &m);
        let Some(t) = store.read_text(&rel)? else {
            continue;
        };
        let month: Month = serde_json::from_str(&t).map_err(|_| unread(&rel))?;
        if month.schema != SCHEMA || month.person != p.id || month.month != m {
            return Err(unread(&rel));
        }
        months.push(month);
    }
    Ok(Held { state, months, old })
}

/// What a pass writes of a person's history: the state it saw, the month
/// its entry is in, and the months to delete.
#[derive(Debug, Clone)]
pub struct Write {
    state_rel: String,
    state: String,
    month: Option<(String, String)>,
    old: Vec<String>,
}

impl Write {
    pub fn write(&self, store: &crate::store::Store) -> Result<(), CliError> {
        if let Some((rel, text)) = &self.month {
            store.write_text(rel, text)?;
        }
        store.write_text(&self.state_rel, &self.state)?;
        for rel in &self.old {
            store.delete(rel)?;
        }
        Ok(())
    }
}

/// The history after this pass: `held` with the entry for what changed
/// since its state, if any, and what to write. Nothing to write when the
/// state is as it was.
pub fn pass(
    p: &Person,
    mut held: Held,
    now: State,
    st: &Standings,
    today: &str,
) -> (Vec<Month>, Option<Write>) {
    let mut month_write = None;
    if let Some(was) = &held.state {
        let mut by = by_now();
        if was.medrec != now.medrec && by.kind != "import" {
            by = By {
                kind: "upgrade".into(),
                from: Some(was.medrec.clone()),
                ..By::default()
            };
        }
        let at = crate::model::now_rfc3339();
        if let Some(e) = entry(was, &now, st, &by, &at, today) {
            let month = at.get(..7).unwrap_or_default().to_string();
            let m = match held.months.iter_mut().find(|m| m.month == month) {
                Some(m) => m,
                None => {
                    held.months.push(Month {
                        schema: SCHEMA.into(),
                        person: p.id.clone(),
                        month: month.clone(),
                        entries: Vec::new(),
                    });
                    held.months.sort_by(|a, b| b.month.cmp(&a.month));
                    held.months
                        .iter_mut()
                        .find(|m| m.month == month)
                        .expect("just added")
                }
            };
            m.entries.insert(0, e);
            month_write = Some((month_rel(p, &month), pretty(m)));
        }
    }
    held.months.truncate(MONTHS);
    if held.state.as_ref() == Some(&now) && month_write.is_none() {
        return (held.months, None);
    }
    let w = Write {
        state_rel: format!("{}/{STATE}", dir_rel(p)),
        state: serde_json::to_string(&now).unwrap_or_default(),
        month: month_write,
        old: held.old,
    };
    (held.months, Some(w))
}

/// Add an entry made elsewhere, as the backfill of a count does.
pub fn add(f: &Folder, p: &Person, e: Entry) -> Result<String, CliError> {
    let month = e.at.get(..7).unwrap_or_default().to_string();
    if month_of(&format!("{month}.json")).is_none() {
        return Err(CliError::Usage("the entry's time is not RFC 3339".into()));
    }
    let rel = month_rel(p, &month);
    let held = read(f, p)?;
    let mut m = held
        .months
        .into_iter()
        .find(|m| m.month == month)
        .unwrap_or(Month {
            schema: SCHEMA.into(),
            person: p.id.clone(),
            month: month.clone(),
            entries: Vec::new(),
        });
    m.entries.push(e);
    m.entries.sort_by(|a, b| b.at.cmp(&a.at));
    f.store.write_text(&rel, &pretty(&m))?;
    Ok(rel)
}

impl Entry {
    /// The entry without the ids in `hidden`, what is about another person:
    /// no answer or view names them, and its counts are told again without
    /// them. A backfilled entry names nothing and stays.
    pub fn without(&self, hidden: &BTreeSet<String>) -> Entry {
        let mut e = self.clone();
        if e.kinds.is_empty() || !e.kinds.keys().any(|id| hidden.contains(id)) {
            return e;
        }
        let keep = |id: &str| !hidden.contains(id);
        for items in [&mut e.records, &mut e.documents].into_iter().flatten() {
            items.added.retain(|id| keep(id));
            items.changed.retain(|x| keep(&x.id));
            items.removed.retain(|x| keep(&x.id));
        }
        e.records = e.records.filter(|i| !i.is_empty());
        e.documents = e.documents.filter(|i| !i.is_empty());
        e.derived.retain(|l| keep(&l.id));
        e.kinds.retain(|id, _| keep(id));
        let open = open(&e, &BTreeSet::new());
        e.counts = serde_json::from_value(open["counts"].clone()).unwrap_or_default();
        e
    }

    /// Whether it tells of anything: an entry of only hidden ids does not.
    pub fn tells(&self) -> bool {
        !self.counts.is_empty()
    }
}

/// What made an entry, in words: `import by mychart`, `upgrade from
/// 0.9.17, backfilled from a count`.
pub fn title(by: &By) -> String {
    let mut who = by.kind.clone();
    if let Some(c) = &by.cli {
        who = format!("{who} by {}", crate::printable(c));
    }
    if let Some(f) = &by.from {
        who = format!("{who} from {}", crate::printable(f));
    }
    if by.backfilled.is_some() {
        who = format!("{who}, backfilled from a count");
    }
    who
}

/// Counts in words: `2 added, 1 changed, 0 removed, 1 bill settled`.
pub fn said(c: &Counts) -> String {
    let sum = |m: &BTreeMap<String, usize>| -> usize { m.values().sum() };
    let mut out = vec![
        format!("{} added", sum(&c.added)),
        format!("{} changed", sum(&c.changed)),
        format!("{} removed", sum(&c.removed)),
    ];
    for (what, m) in &c.derived {
        out.push(format!("{} {}", sum(m), what.replace('_', " ")));
    }
    out.join(", ")
}

/// An entry as the views give it: without `kinds`, with `open`, its counts
/// and derived lines without the ids in `private`.
fn shown(e: &Entry, private: &BTreeSet<String>) -> Value {
    let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("kinds");
    }
    v["open"] = serde_json::to_value(open(e, private)).unwrap_or(Value::Null);
    v
}

/// An entry's counts and derived lines without what is private.
pub fn open(e: &Entry, private: &BTreeSet<String>) -> Value {
    if e.kinds.is_empty() {
        // A backfilled entry names nothing.
        return json!({"counts": e.counts});
    }
    let mut c = Counts::default();
    let kind = |id: &str| e.kinds.get(id).cloned().unwrap_or_else(|| "unknown".into());
    let is_open = |id: &str| !private.contains(id);
    for items in [&e.records, &e.documents].into_iter().flatten() {
        for id in items.added.iter().filter(|i| is_open(i)) {
            *c.added.entry(kind(id)).or_default() += 1;
        }
        for x in items.changed.iter().filter(|x| is_open(&x.id)) {
            *c.changed.entry(kind(&x.id)).or_default() += 1;
        }
        for x in items.removed.iter().filter(|x| is_open(&x.id)) {
            *c.removed.entry(kind(&x.id)).or_default() += 1;
        }
    }
    let lines: Vec<&Line> = e.derived.iter().filter(|l| is_open(&l.id)).collect();
    for l in &lines {
        *c.derived
            .entry(l.what.clone())
            .or_default()
            .entry(kind(&l.id))
            .or_default() += 1;
    }
    let mut out = json!({"counts": c});
    if !lines.is_empty() {
        out["derived"] = serde_json::to_value(lines).unwrap_or(Value::Null);
    }
    out
}

/// The views of a person's history: the month index, and each month's file
/// by its name.
pub fn views(
    pid: &str,
    months: &[Month],
    private: &BTreeSet<String>,
    hidden: &BTreeSet<String>,
) -> (Value, Vec<(String, Value)>) {
    let mut index = Vec::new();
    let mut files = Vec::new();
    for m in months.iter().take(MONTHS) {
        let mut counts = Counts::default();
        let mut open_counts = Counts::default();
        let entries: Vec<Value> = m
            .entries
            .iter()
            .map(|e| e.without(hidden))
            .filter(Entry::tells)
            .map(|e| {
                let e = &e;
                counts.add(&e.counts);
                let v = shown(e, private);
                if let Ok(c) = serde_json::from_value::<Counts>(v["open"]["counts"].clone()) {
                    open_counts.add(&c);
                }
                v
            })
            .collect();
        index.push(json!({
            "month": m.month,
            "at": m.entries.first().map(|e| e.at.clone()),
            "counts": counts,
            "open": open_counts,
        }));
        files.push((
            format!("changes-{}.json", m.month),
            json!({"schema": SCHEMA, "person": pid, "month": m.month, "entries": entries}),
        ));
    }
    (
        json!({"schema": INDEX_SCHEMA, "person": pid, "months": index}),
        files,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(records: &[(&str, &str, &str)]) -> State {
        State {
            schema: STATE_SCHEMA.into(),
            person: "p_test".into(),
            medrec: env!("CARGO_PKG_VERSION").into(),
            records: records
                .iter()
                .map(|(id, kind, h)| {
                    (
                        id.to_string(),
                        Snap {
                            kind: kind.to_string(),
                            fields: BTreeMap::from([("status".into(), h.to_string())]),
                        },
                    )
                })
                .collect(),
            ..State::default()
        }
    }

    fn standings() -> Standings {
        serde_json::from_value(json!({"schema": "x", "person": "p_test", "sources": [],
            "order": {}, "records": {}}))
        .unwrap()
    }

    #[test]
    fn an_entry_names_what_was_added_changed_and_removed() {
        let was = state(&[("r_a", "condition", "1"), ("r_b", "medication", "1")]);
        let mut now = state(&[("r_a", "condition", "2"), ("r_c", "result", "1")]);
        now.derived.flagged.insert("r_c".into(), "high".into());
        now.derived
            .current
            .insert("condition".into(), BTreeSet::from(["r_a".to_string()]));
        let by = By::kind("import");
        let e = entry(
            &was,
            &now,
            &standings(),
            &by,
            "2026-03-06T10:00:00Z",
            "2026-03-06",
        )
        .unwrap();
        let r = e.records.as_ref().unwrap();
        assert_eq!(r.added, vec!["r_c"]);
        assert_eq!(r.changed[0].fields, vec!["status"]);
        assert_eq!(r.changed[0].why, "new_version");
        assert_eq!(r.removed[0].why, "not_served");
        assert_eq!(e.counts.added["result"], 1);
        assert_eq!(e.counts.derived["result_flagged"]["result"], 1);
        assert_eq!(e.counts.derived["now_current"]["condition"], 1);
        // The same state again is no entry.
        assert!(entry(
            &now,
            &now,
            &standings(),
            &by,
            "2026-03-06T10:00:00Z",
            "2026-03-06"
        )
        .is_none());
    }

    #[test]
    fn open_leaves_out_what_is_private() {
        let was = state(&[]);
        let now = state(&[("r_a", "condition", "1"), ("r_b", "condition", "1")]);
        let e = entry(
            &was,
            &now,
            &standings(),
            &By::kind("reindex"),
            "2026-03-06T10:00:00Z",
            "2026-03-06",
        )
        .unwrap();
        let private = BTreeSet::from(["r_b".to_string()]);
        let o = open(&e, &private);
        assert_eq!(o["counts"]["added"]["condition"], 1);
        let m = Month {
            schema: SCHEMA.into(),
            person: "p_test".into(),
            month: "2026-03".into(),
            entries: vec![e],
        };
        let (index, files) = views("p_test", &[m], &private, &BTreeSet::new());
        assert_eq!(index["months"][0]["counts"]["added"]["condition"], 2);
        assert_eq!(index["months"][0]["open"]["added"]["condition"], 1);
        assert_eq!(files[0].0, "changes-2026-03.json");
        assert!(files[0].1["entries"][0].get("kinds").is_none());
    }

    #[test]
    fn a_flag_is_one_word() {
        let r = |i: &str| -> Record {
            serde_json::from_value(json!({"id": "r_x", "kind": "result", "key": "k",
                "display": "x", "provenance": [], "fields": {"interpretation": i}}))
            .unwrap()
        };
        assert_eq!(flag_of(&r("H")).as_deref(), Some("high"));
        assert_eq!(flag_of(&r("Critical high")).as_deref(), Some("critical"));
        assert_eq!(flag_of(&r("Normal")), None);
        assert_eq!(flag_of(&r("Positive")).as_deref(), Some("abnormal"));
    }

    #[test]
    fn a_month_name_has_its_shape() {
        assert_eq!(month_of("2026-03.json"), Some("2026-03"));
        assert_eq!(month_of("state.json"), None);
        assert_eq!(month_of("2026-3.json"), None);
    }
}
