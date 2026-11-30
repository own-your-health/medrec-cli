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
    /// `import`, `reindex`, `upgrade`, `mark`, `intake` or `edit`.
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
/// Each person's imports filed by this process, in order.
static FILED: Mutex<BTreeMap<String, Vec<By>>> = Mutex::new(BTreeMap::new());
/// The `household.json` source of each person's import being filed.
static SOURCE: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());

/// Say who makes this process's writes. The last word stands.
pub fn set_by(by: By) {
    *BY.lock().unwrap_or_else(|e| e.into_inner()) = Some(by);
}

/// The `household.json` source the import being filed for `pid` reads.
pub fn source_of(pid: &str, source: Option<String>) {
    SOURCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(pid.into(), source);
}

/// An import filed for `pid`: its CLI and run, with the source said before.
pub fn filed(pid: &str, cli: &str, cli_version: &str, import: &str) {
    let source = SOURCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pid)
        .flatten();
    FILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(pid.into())
        .or_default()
        .push(By {
            kind: "import".into(),
            cli: Some(cli.into()),
            cli_version: Some(cli_version.into()),
            source,
            import: Some(import.into()),
            ..By::default()
        });
}

fn by_now() -> By {
    let by = BY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    by.unwrap_or_else(|| By::kind("edit"))
}

/// Who made the writes a pass finds of `pid`. In an import, the person's own
/// filing; of more than one, what they share; a person with none filed was
/// changed by something else (a linked person's import, a decision), an
/// edit.
///
/// A pass takes the person's filings: what a later pass of this process
/// finds (a refresh's decisions, after its imports) was not an import.
pub fn by_for(pid: &str) -> By {
    let filed = FILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pid)
        .unwrap_or_default();
    by_of(by_now(), &filed)
}

fn by_of(by: By, filed: &[By]) -> By {
    if by.kind != "import" {
        return by;
    }
    let Some(last) = filed.last() else {
        return By::kind("edit");
    };
    let same = |f: fn(&By) -> &Option<String>| filed.iter().all(|b| f(b) == f(last));
    let mut out = By {
        pass: by.pass,
        ..By::kind("import")
    };
    if same(|b| &b.cli) {
        out.cli = last.cli.clone();
        if same(|b| &b.cli_version) {
            out.cli_version = last.cli_version.clone();
        }
    }
    if same(|b| &b.source) {
        out.source = last.source.clone();
    }
    if filed.len() == 1 {
        out.import = last.import.clone();
    }
    out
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
    /// The ids private when this pass saw them, and about another person.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub private: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub another: BTreeSet<String>,
    /// The ids gone while private, and while about another person: nothing
    /// judges them now, and the history still names them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closed: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closed_another: BTreeSet<String>,
    /// This write's own id: an entry told against the state names it as
    /// its `base`. Two states alike but for it are the same.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub write: String,
}

/// The ids private now, by `private.json`. Without the marks or labels,
/// what they made private stays so as the last pass judged it.
pub fn private_now(private: &Value, was: Option<&State>) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = crate::private::Private::of(private)
        .items
        .into_keys()
        .collect();
    if private["marks_unreadable"] == true || private["labels_unreadable"] == true {
        out.extend(was.iter().flat_map(|s| s.private.clone()));
    }
    out
}

impl State {
    /// Judge privacy as of now: `private` and `another` as this pass finds
    /// them among `present` (every id the person has now), and what left
    /// while private or about another person kept closed. Without a state
    /// before, every id of `named` (those the months kept name) that is
    /// gone.
    pub fn judged(
        mut self,
        was: Option<&State>,
        private: BTreeSet<String>,
        another: BTreeSet<String>,
        present: &BTreeSet<String>,
        named: &BTreeSet<String>,
    ) -> State {
        let left = |then: &BTreeSet<String>, kept: &BTreeSet<String>| -> BTreeSet<String> {
            then.iter()
                .chain(kept)
                .filter(|id| !present.contains(*id))
                .cloned()
                .collect()
        };
        match was {
            Some(w) => {
                self.closed = left(&w.private, &w.closed);
                self.closed_another = left(&w.another, &w.closed_another);
            }
            // No state, and months that name ids: what is gone of them was
            // judged by a state no longer here, and stays closed.
            None => {
                self.closed = left(named, &BTreeSet::new());
                self.closed_another = self.closed.clone();
            }
        }
        self.private = private;
        self.write = was.map(|w| w.write.clone()).unwrap_or_default();
        self.another = another;
        self
    }

    /// Whether it says what `o` says, whatever write each is.
    pub fn same(&self, o: &State) -> bool {
        let mut a = self.clone();
        a.write = o.write.clone();
        a == *o
    }

    /// The ids no answer about the whole household names.
    pub fn not_open(&self) -> BTreeSet<String> {
        self.private.union(&self.closed).cloned().collect()
    }

    /// The ids no answer names.
    pub fn hidden(&self) -> BTreeSet<String> {
        self.another.union(&self.closed_another).cloned().collect()
    }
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
        ..State::default()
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
    /// The `write` id of the state the entry was told against, absent when
    /// it had none. Kept in the folder, not in the views: a pass whose state
    /// was not written after its entry is told again in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl Entry {
    /// The entry as it is given: without what only the folder keeps.
    pub fn given(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("kinds");
            o.remove("base");
        }
        v
    }
}

/// A month of a person's history, newest entry first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Month {
    pub schema: String,
    pub person: String,
    pub month: String,
    pub entries: Vec<Entry>,
    /// The entries this pass tells again, which a write leaves out of the
    /// file as it reads it again. Never written.
    #[serde(skip)]
    pub dropped: Vec<String>,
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
        "reindex" => "reread",
        // A mark, an edit, papers filed.
        _ => "edit",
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
        match was.records.get(id) {
            None => {
                kinds.insert(id.clone(), s.kind.clone());
                records.added.push(id.clone());
                *counts.added.entry(s.kind.clone()).or_default() += 1;
            }
            Some(w) => {
                let fields = differ(&w.fields, &s.fields);
                if !fields.is_empty() {
                    kinds.insert(id.clone(), s.kind.clone());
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
        match was.documents.get(id) {
            None => {
                kinds.insert(id.clone(), paper.into());
                documents.added.push(id.clone());
                *counts.added.entry(paper.into()).or_default() += 1;
            }
            Some(w) => {
                let fields = differ(w, f);
                if !fields.is_empty() {
                    kinds.insert(id.clone(), paper.into());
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
    // A source's bill is a record, settled by its own id; a statement a
    // paper.
    for id in b.settled.difference(&a.settled) {
        let kind = now
            .records
            .get(id)
            .or_else(|| was.records.get(id))
            .map_or(paper, |s| s.kind.as_str());
        line("bill_settled", id, kind, None, None);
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
        base: None,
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
    /// Why a file of it does not read, when one does not.
    pub unreadable: Option<String>,
}

/// Read a person's history. A file that does not read is an error, named,
/// and nothing of it is written over.
pub fn read(f: &Folder, p: &Person) -> Result<Held, CliError> {
    let held = read_all(f, p)?;
    match held.unreadable {
        Some(why) => Err(CliError::Other(why)),
        None => Ok(held),
    }
}

/// [`read`], with a file that does not read said in `unreadable` and
/// nothing else held. An error is one of the store's.
pub fn read_all(f: &Folder, p: &Person) -> Result<Held, CliError> {
    let store = &f.store;
    let dir = dir_rel(p);
    let state_rel = format!("{dir}/{STATE}");
    let unread = |rel: &str, later: bool| -> Held {
        let why = if later {
            format!(
                "{} was written by a later medrec: upgrade medrec to read the history",
                store.display_path(rel)
            )
        } else {
            format!(
                "{} does not read as medrec's history: move {} aside, and the next views pass starts the history again",
                store.display_path(rel),
                store.display_path(&dir)
            )
        };
        Held {
            unreadable: Some(why),
            ..Held::default()
        }
    };
    let later = |v: &Value, schema: &str| {
        v["schema"]
            .as_str()
            .is_some_and(|s| s != schema && s.split('/').next() == schema.split('/').next())
    };
    // A file that is there and is not text does not read; a store error is
    // an error.
    let text = |rel: &str| -> Result<Result<Option<String>, ()>, CliError> {
        match store.read_text(rel) {
            Ok(t) => Ok(Ok(t)),
            Err(e) => match store.read_bytes(rel) {
                Ok(b) if std::str::from_utf8(&b).is_err() => Ok(Err(())),
                _ => Err(e),
            },
        }
    };
    let state = match text(&state_rel)? {
        Err(()) => return Ok(unread(&state_rel, false)),
        Ok(t) => t,
    };
    let state = match state {
        Some(t) => {
            let v: Value = match serde_json::from_str(&t) {
                Ok(v) => v,
                Err(_) => return Ok(unread(&state_rel, false)),
            };
            if later(&v, STATE_SCHEMA) {
                return Ok(unread(&state_rel, true));
            }
            match serde_json::from_value::<State>(v) {
                Ok(s) if s.schema == STATE_SCHEMA && s.person == p.id => Some(s),
                _ => return Ok(unread(&state_rel, false)),
            }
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
        let t = match text(&rel)? {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(()) => return Ok(unread(&rel, false)),
        };
        let v: Value = match serde_json::from_str(&t) {
            Ok(v) => v,
            Err(_) => return Ok(unread(&rel, false)),
        };
        if later(&v, SCHEMA) {
            return Ok(unread(&rel, true));
        }
        match serde_json::from_value::<Month>(v) {
            Ok(month) if month.schema == SCHEMA && month.person == p.id && month.month == m => {
                months.push(month)
            }
            _ => return Ok(unread(&rel, false)),
        }
    }
    Ok(Held {
        state,
        months,
        old,
        unreadable: None,
    })
}

/// What a pass writes of a person's history: the state it saw, the month
/// its entry is in, and the months to delete.
#[derive(Debug, Clone)]
pub struct Write {
    state_rel: String,
    state: String,
    months: Vec<(String, Month)>,
    old: Vec<String>,
}

impl Write {
    /// The month first, then the state: a pass cut short between them is
    /// told again in its entry's place (`base`). The month is read again
    /// just before, so an entry another machine wrote since stays.
    pub fn write(&self, store: &crate::store::Store) -> Result<(), CliError> {
        for (rel, m) in &self.months {
            let mut m = m.clone();
            if let Some(t) = store.read_text(rel)? {
                if let Ok(there) = serde_json::from_str::<Month>(&t) {
                    let ours: BTreeSet<String> = m.entries.iter().map(|e| e.id.clone()).collect();
                    let bases: BTreeSet<String> =
                        m.entries.iter().filter_map(|e| e.base.clone()).collect();
                    let dropped = m.dropped.clone();
                    m.entries.extend(there.entries.into_iter().filter(|e| {
                        !ours.contains(&e.id)
                            && !dropped.contains(&e.id)
                            && e.base.as_ref().is_none_or(|b| !bases.contains(b))
                    }));
                    m.entries.sort_by(|a, b| b.at.cmp(&a.at));
                }
            }
            store.write_text(rel, &pretty(&m))?;
        }
        store.write_text(&self.state_rel, &self.state)?;
        // A month past those kept that does not go (another account's, on a
        // shared folder) is shown nowhere; a later pass tries again.
        for rel in &self.old {
            if let Err(e) = store.delete(rel) {
                if !crate::viewfiles::is_quiet() {
                    eprintln!(
                        "warning: could not delete the expired history month {}: {}; a later pass tries again",
                        store.display_path(rel),
                        crate::printable(&e.to_string())
                    );
                }
            }
        }
        Ok(())
    }
}

/// The history after this pass: `held` with the entry for what changed
/// since its state, if any, and what to write. Nothing to write when the
/// state is as it was and no month is to go.
pub fn pass(
    p: &Person,
    mut held: Held,
    now: State,
    st: &Standings,
    today: &str,
) -> (Vec<Month>, Option<Write>) {
    let mut touched: BTreeSet<String> = BTreeSet::new();
    // Taken by every pass of the person, one that only starts the history
    // too: a later pass of this process was not that import.
    let by = by_for(&p.id);
    if let Some(was) = &held.state {
        let mut by = by;
        if was.medrec != now.medrec && by.kind != "import" {
            by = By {
                kind: "upgrade".into(),
                from: Some(was.medrec.clone()),
                ..By::default()
            };
        }
        let at = crate::model::now_rfc3339();
        let base = was.write.clone();
        // An entry told against this same state was written by a pass whose
        // state was not: this one is told in its place.
        for m in &mut held.months {
            let mut dropped = Vec::new();
            m.entries.retain(|e| {
                let again = !base.is_empty() && e.base.as_deref() == Some(base.as_str());
                if again {
                    dropped.push(e.id.clone());
                }
                !again
            });
            if !dropped.is_empty() {
                touched.insert(m.month.clone());
                m.dropped = dropped;
            }
        }
        if let Some(mut e) = entry(was, &now, st, &by, &at, today) {
            e.base = (!base.is_empty()).then_some(base);
            let month = at.get(..7).unwrap_or_default().to_string();
            let m = match held.months.iter_mut().find(|m| m.month == month) {
                Some(m) => m,
                None => {
                    held.months.push(Month {
                        schema: SCHEMA.into(),
                        person: p.id.clone(),
                        month: month.clone(),
                        entries: Vec::new(),
                        dropped: Vec::new(),
                    });
                    held.months.sort_by(|a, b| b.month.cmp(&a.month));
                    held.months
                        .iter_mut()
                        .find(|m| m.month == month)
                        .expect("just added")
                }
            };
            m.entries.insert(0, e);
            touched.insert(month);
        }
    }
    // The months past those kept go, the one this entry pushed out too.
    if held.months.len() > MONTHS {
        for m in held.months.split_off(MONTHS) {
            held.old.push(month_rel(p, &m.month));
        }
    }
    let months: Vec<(String, Month)> = held
        .months
        .iter()
        .filter(|m| touched.contains(&m.month))
        .map(|m| (month_rel(p, &m.month), m.clone()))
        .collect();
    if held.state.as_ref().is_some_and(|s| s.same(&now)) && months.is_empty() && held.old.is_empty()
    {
        return (held.months, None);
    }
    let mut now = now;
    now.write = crate::ids::new("w");
    let w = Write {
        state_rel: format!("{}/{STATE}", dir_rel(p)),
        state: serde_json::to_string(&now).unwrap_or_default(),
        months,
        old: held.old,
    };
    (held.months, Some(w))
}

/// The oldest month a person's history keeps, of `today`'s.
pub fn oldest_kept(today: &str) -> String {
    let y: i32 = today.get(..4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let m: i32 = today.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(1);
    let n = y * 12 + (m - 1) - (MONTHS as i32 - 1);
    format!("{:04}-{:02}", n.div_euclid(12), n.rem_euclid(12) + 1)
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
            dropped: Vec::new(),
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
        if e.by.backfilled.is_some() || !e.kinds.keys().any(|id| hidden.contains(id)) {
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
    let mut v = e.given();
    v["open"] = serde_json::to_value(open(e, private)).unwrap_or(Value::Null);
    v
}

/// An entry's counts and derived lines without what is private.
pub fn open(e: &Entry, private: &BTreeSet<String>) -> Value {
    if e.by.backfilled.is_some() {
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

/// The ids the months name.
pub fn named(months: &[Month]) -> BTreeSet<String> {
    months
        .iter()
        .flat_map(|m| &m.entries)
        .flat_map(|e| e.kinds.keys())
        .cloned()
        .collect()
}

/// Whether `name` is a month file's, `YYYY-MM.json`.
pub fn is_month_file(name: &str) -> bool {
    month_of(name).is_some()
}

/// The index of a history of no months.
pub fn empty_index(pid: &str) -> Value {
    json!({"schema": INDEX_SCHEMA, "person": pid, "months": []})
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
        // The index gives only what is open (0.9.20): beside it, the whole
        // counts would tell how much of the month is private. The month's
        // own entries keep both.
        let mut open_counts = Counts::default();
        // The newest entry with anything open: an update of only what is
        // private gives the index no time, as it gives it no count.
        let mut open_at: Option<Value> = None;
        let entries: Vec<Value> = m
            .entries
            .iter()
            .map(|e| e.without(hidden))
            .filter(Entry::tells)
            .map(|e| {
                let v = shown(&e, private);
                if let Ok(c) = serde_json::from_value::<Counts>(v["open"]["counts"].clone()) {
                    if !c.is_empty() && open_at.is_none() {
                        open_at = Some(v["at"].clone());
                    }
                    open_counts.add(&c);
                }
                v
            })
            .collect();
        // A month of only what is hidden is in no view.
        if entries.is_empty() {
            continue;
        }
        // `at` is the newest entry's with anything open, absent when none
        // is: a shared screen skips a month whose `open` counts nothing.
        let mut month = json!({"month": m.month, "open": open_counts});
        if let Some(at) = open_at {
            month["at"] = at;
        }
        index.push(month);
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
            dropped: Vec::new(),
        };
        let (index, files) = views("p_test", &[m], &private, &BTreeSet::new());
        assert!(index["months"][0].get("counts").is_none(), "{index}");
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

    fn person() -> Person {
        serde_json::from_value(json!({"id": "p_test", "name": "Robin Testperson",
            "folder": "Robin Testperson", "created_at": "2026-01-01T00:00:00Z"}))
        .unwrap()
    }

    fn month(m: &str, ids: &[&str]) -> Month {
        Month {
            schema: SCHEMA.into(),
            person: "p_test".into(),
            month: m.into(),
            entries: ids
                .iter()
                .map(|id| Entry {
                    id: id.to_string(),
                    at: format!("{m}-02T10:00:00Z"),
                    medrec: "0.9.19".into(),
                    by: By::kind("edit"),
                    records: None,
                    documents: None,
                    derived: Vec::new(),
                    counts: Counts {
                        added: BTreeMap::from([("condition".into(), 1)]),
                        ..Counts::default()
                    },
                    kinds: BTreeMap::new(),
                    base: None,
                })
                .collect(),
            dropped: Vec::new(),
        }
    }

    #[test]
    fn a_month_pushed_past_those_kept_is_deleted() {
        let p = person();
        let was = state(&[("r_a", "condition", "1")]);
        // 18 months, none of them this one.
        // 2002-06 back to 2001-01.
        let months: Vec<Month> = (0..18)
            .map(|i| {
                let n = 2002 * 12 + 5 - i;
                month(&format!("{}-{:02}", n / 12, n % 12 + 1), &["g_x"])
            })
            .collect();
        let held = Held {
            state: Some(was.clone()),
            months: months.clone(),
            old: Vec::new(),
            unreadable: None,
        };
        let now = state(&[("r_a", "condition", "2")]);
        let (kept, w) = pass(&p, held, now, &standings(), "2026-11-29");
        let w = w.expect("a write");
        assert_eq!(kept.len(), MONTHS);
        assert_eq!(w.old, vec![month_rel(&p, "2001-01")]);
        // A state as it was still deletes a month past those kept.
        let held = Held {
            state: Some(was.clone()),
            months,
            old: vec![month_rel(&p, "2000-12")],
            unreadable: None,
        };
        let (_, w) = pass(&p, held, was, &standings(), "2026-11-29");
        assert_eq!(w.expect("a write").old, vec![month_rel(&p, "2000-12")]);
    }

    #[test]
    fn an_entry_whose_state_was_not_written_is_told_again_in_its_place() {
        let p = person();
        let was = state(&[("r_a", "condition", "1")]);
        let mut m = month(&crate::model::now_rfc3339()[..7], &["g_first"]);
        let mut was = was;
        was.write = "w_first".into();
        m.entries[0].base = Some("w_first".into());
        let held = Held {
            state: Some(was),
            months: vec![m],
            old: Vec::new(),
            unreadable: None,
        };
        let now = state(&[("r_a", "condition", "2"), ("r_b", "result", "1")]);
        let (months, w) = pass(&p, held, now, &standings(), "2026-11-29");
        let entries = &months[0].entries;
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_ne!(entries[0].id, "g_first");
        let w = w.expect("a write");
        assert_eq!(w.months.len(), 1);
        assert_eq!(w.months[0].1.dropped, vec!["g_first".to_string()]);
    }

    #[test]
    fn what_left_while_private_stays_out_of_open() {
        let was = state(&[("r_a", "condition", "1"), ("r_b", "condition", "1")]).judged(
            None,
            BTreeSet::from(["r_a".into()]),
            BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
        );
        let present = BTreeSet::from(["r_b".to_string()]);
        let now = state(&[("r_b", "condition", "1")]).judged(
            Some(&was),
            BTreeSet::new(),
            BTreeSet::new(),
            &present,
            &BTreeSet::new(),
        );
        assert!(now.closed.contains("r_a"));
        assert!(now.not_open().contains("r_a"));
        let e = entry(
            &was,
            &now,
            &standings(),
            &By::kind("import"),
            "2026-11-29T00:00:00Z",
            "2026-11-29",
        )
        .expect("r_a removed");
        let o = open(&e, &now.not_open());
        assert!(o["counts"].get("removed").is_none(), "{o}");
        // Back again and open, it is judged as it is.
        let present = BTreeSet::from(["r_a".to_string(), "r_b".to_string()]);
        let again = state(&[("r_a", "condition", "1")]).judged(
            Some(&now),
            BTreeSet::new(),
            BTreeSet::new(),
            &present,
            &BTreeSet::new(),
        );
        assert!(!again.not_open().contains("r_a"));
    }

    #[test]
    fn each_person_is_credited_with_their_own_import() {
        let import = By::kind("import");
        let one = |cli: &str, source: &str, run: &str| By {
            kind: "import".into(),
            cli: Some(cli.into()),
            cli_version: Some("1.0.0".into()),
            source: Some(source.into()),
            import: Some(run.into()),
            ..By::default()
        };
        let a = by_of(import.clone(), &[one("fakeprov", "s_a", "i_a")]);
        assert_eq!(
            (a.source.as_deref(), a.import.as_deref()),
            (Some("s_a"), Some("i_a"))
        );
        // Two of one person's sources: what they share, and no run.
        let two = by_of(
            import.clone(),
            &[one("fakeprov", "s_a", "i_a"), one("fakeprov", "s_b", "i_b")],
        );
        assert_eq!(
            (two.cli.as_deref(), two.source, two.import),
            (Some("fakeprov"), None, None)
        );
        // A person the import filed nothing for was changed by something else.
        assert_eq!(by_of(import, &[]).kind, "edit");
        assert_eq!(by_of(By::kind("reindex"), &[]).kind, "reindex");
    }

    #[test]
    fn the_oldest_month_kept_is_seventeen_before_this_one() {
        assert_eq!(oldest_kept("2026-11-29"), "2025-06");
        assert_eq!(oldest_kept("2026-01-01"), "2024-08");
    }

    #[test]
    fn a_state_that_comes_back_keeps_the_entries_told_before() {
        let p = person();
        let a = state(&[("r_a", "condition", "1")]);
        let b = state(&[("r_a", "condition", "2")]);
        let held = Held {
            state: Some(a.clone()),
            ..Held::default()
        };
        let (months, w) = pass(&p, held, b.clone(), &standings(), "2026-11-29");
        let w = w.expect("a write");
        let b: State = serde_json::from_str(&w.state).unwrap();
        let first = months[0].entries[0].id.clone();
        // Back to A, then a pass of nothing new: the entry of A to B stays.
        let held = Held {
            state: Some(b),
            months,
            ..Held::default()
        };
        let (months, w) = pass(&p, held, a.clone(), &standings(), "2026-11-29");
        let a2: State = serde_json::from_str(&w.expect("a write").state).unwrap();
        let held = Held {
            state: Some(a2),
            months,
            ..Held::default()
        };
        let (months, _) = pass(&p, held, a, &standings(), "2026-11-29");
        let ids: Vec<&str> = months
            .iter()
            .flat_map(|m| &m.entries)
            .map(|e| e.id.as_str())
            .collect();
        assert!(ids.contains(&first.as_str()), "{ids:?}");
        assert_eq!(ids.len(), 2, "{ids:?}");
    }

    #[test]
    fn an_entry_keeps_the_kinds_of_what_it_names_alone() {
        let was = state(&[("r_a", "condition", "1"), ("r_b", "condition", "1")]);
        let now = state(&[("r_a", "condition", "2"), ("r_b", "condition", "1")]);
        let e = entry(
            &was,
            &now,
            &standings(),
            &By::kind("edit"),
            "2026-11-29T00:00:00Z",
            "2026-11-29",
        )
        .unwrap();
        assert_eq!(e.kinds.keys().collect::<Vec<_>>(), vec!["r_a"]);
        // Of only what is hidden, it tells nothing.
        assert!(!e.without(&BTreeSet::from(["r_a".to_string()])).tells());
    }

    #[test]
    fn without_a_state_what_the_months_name_and_is_gone_stays_closed() {
        let named = BTreeSet::from(["r_gone".to_string(), "r_here".to_string()]);
        let present = BTreeSet::from(["r_here".to_string()]);
        let now = state(&[("r_here", "condition", "1")]).judged(
            None,
            BTreeSet::new(),
            BTreeSet::new(),
            &present,
            &named,
        );
        assert!(now.not_open().contains("r_gone"));
        assert!(now.hidden().contains("r_gone"));
        assert!(!now.not_open().contains("r_here"));
    }

    #[test]
    fn a_pass_takes_the_persons_filings() {
        filed("p_takes0000000000000000", "fakeprov", "1.0.0", "i_x");
        let _ = by_for("p_takes0000000000000000");
        let left = FILED.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!left.contains_key("p_takes0000000000000000"));
    }

    #[test]
    fn without_the_marks_what_was_private_stays_so() {
        let mut was = state(&[("r_a", "condition", "1")]);
        was.private = BTreeSet::from(["r_a".to_string()]);
        let none = json!({"schema": "medrec-private/v1", "person": "p_test",
            "records": {}, "documents": {}, "events": {}, "studies": {}});
        assert!(private_now(&none, Some(&was)).is_empty());
        let mut unread = none.clone();
        unread["marks_unreadable"] = true.into();
        assert!(private_now(&unread, Some(&was)).contains("r_a"));
        let mut unread = none;
        unread["labels_unreadable"] = true.into();
        assert!(private_now(&unread, Some(&was)).contains("r_a"));
    }

    #[test]
    fn a_pass_that_starts_the_history_takes_the_filings_too() {
        let mut p = person();
        p.id = "p_starts000000000000000".into();
        filed(&p.id, "fakeprov", "1.0.0", "i_x");
        let (_, w) = pass(&p, Held::default(), state(&[]), &standings(), "2026-11-29");
        assert!(w.is_some());
        let left = FILED.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!left.contains_key(&p.id));
    }

    #[test]
    fn a_source_bill_settled_is_counted_as_the_bill_it_is() {
        let was = state(&[]);
        let mut now = state(&[]);
        now.records.insert(
            "r_bill".into(),
            Snap {
                kind: "bill".into(),
                fields: BTreeMap::from([("status".into(), "1".into())]),
            },
        );
        now.derived.settled.insert("r_bill".into());
        let e = entry(
            &was,
            &now,
            &standings(),
            &By::kind("import"),
            "2026-11-29T00:00:00Z",
            "2026-11-29",
        )
        .unwrap();
        assert_eq!(e.kinds["r_bill"], "bill");
        let o = open(&e, &BTreeSet::new());
        assert_eq!(
            serde_json::from_value::<Counts>(o["counts"].clone()).unwrap(),
            e.counts
        );
    }

    #[test]
    fn a_month_tells_only_of_what_it_shows() {
        let mut m = month("2026-03", &["g_old", "g_hidden"]);
        m.entries[1].at = "2026-03-20T10:00:00Z".into();
        m.entries[1].records = Some(Items {
            added: vec!["r_other".into()],
            ..Items::default()
        });
        m.entries[1].kinds = BTreeMap::from([("r_other".into(), "condition".into())]);
        m.entries.sort_by(|a, b| b.at.cmp(&a.at));
        let only = month("2026-04", &[]);
        let mut hidden_only = month("2026-05", &["g_h"]);
        hidden_only.entries[0].records = m.entries[0].records.clone();
        hidden_only.entries[0].kinds = m.entries[0].kinds.clone();
        let hidden = BTreeSet::from(["r_other".to_string()]);
        let (index, files) = views("p_test", &[hidden_only, only, m], &BTreeSet::new(), &hidden);
        let months = index["months"].as_array().unwrap();
        assert_eq!(months.len(), 1, "{index}");
        // Its one entry shown names nothing, so nothing in it is open.
        assert!(months[0].get("at").is_none(), "{index}");
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn the_index_gives_no_time_of_an_update_of_only_what_is_private() {
        let with = |e: &mut Entry, at: &str, id: &str| {
            e.at = at.into();
            e.records = Some(Items {
                added: vec![id.into()],
                ..Items::default()
            });
            e.kinds = BTreeMap::from([(id.into(), "condition".into())]);
        };
        let mut m = month("2026-03", &["g_private", "g_open"]);
        with(&mut m.entries[0], "2026-03-20T10:00:00Z", "r_private");
        with(&mut m.entries[1], "2026-03-02T10:00:00Z", "r_open");
        let mut only = month("2026-04", &["g_alone"]);
        with(&mut only.entries[0], "2026-04-09T10:00:00Z", "r_private");
        let private = BTreeSet::from(["r_private".to_string()]);
        let (index, files) = views("p_test", &[only, m], &private, &BTreeSet::new());
        let months = index["months"].as_array().unwrap();
        assert_eq!(months.len(), 2, "{index}");
        // A month of only what is private: no time, and nothing open.
        assert!(months[0].get("at").is_none(), "{index}");
        assert_eq!(months[0]["open"], json!({}), "{index}");
        // Else its newest update with anything open.
        assert_eq!(months[1]["at"], "2026-03-02T10:00:00Z", "{index}");
        assert_eq!(months[1]["open"]["added"]["condition"], 1, "{index}");
        assert!(months[1].get("counts").is_none(), "{index}");
        // The person's own month files keep every entry.
        assert_eq!(files[1].1["entries"].as_array().unwrap().len(), 2);
    }
}
