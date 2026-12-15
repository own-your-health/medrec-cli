//! What a `medrec reindex` would change in the views, counted before it is run:
//! what its records would make of them against what the folder has. Counts
//! alone, so that they can be shown to anyone: no name, date, amount or id, and
//! no kind of questionnaire that there is one of.

use std::collections::{BTreeMap, BTreeSet};

use pk_cli_core::CliError;
use serde::Serialize;
use serde_json::Value;

use crate::about;
use crate::model::{Document, Person, PersonIndex, Record};
use crate::questionnaires;
use crate::standing::{self, Is, Standings};
use crate::views;

pub type Counts = BTreeMap<String, usize>;

/// How a list would be otherwise.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Moved {
    pub added: usize,
    pub removed: usize,
    /// In both, with other words or amounts. A list of ids alone has none.
    pub changed: usize,
    /// Of those removed, how many by each reason (0.9.16 and later): of a
    /// current list `<source>: <reason>`, `<source>` the CLI that gave the
    /// record and `<reason>` what its words say; of the bills' lists what
    /// became of it.
    #[serde(skip_serializing_if = "Counts::is_empty")]
    pub removed_by: Counts,
    /// Of those in both, how many differ in each field (0.9.16 and later):
    /// the fields that count as changed and those a rule sets.
    #[serde(skip_serializing_if = "Counts::is_empty")]
    pub changed_by: Counts,
}

/// What of a person's views the counts are of; none of those there are not.
#[derive(Default)]
pub(crate) struct Views {
    events: Value,
    bills: Value,
    private: Value,
    standing: Option<Standings>,
}

impl Views {
    /// By what `read` says each of the person's views, in the directory `at`,
    /// is.
    pub fn read(
        at: &str,
        read: impl Fn(&str) -> Result<Option<Value>, CliError>,
    ) -> Result<Views, CliError> {
        let view = |name: &str| Ok::<Value, CliError>(read(name)?.unwrap_or_default());
        let standing = read(standing::FILE)?.map(serde_json::from_value);
        // Not what the parser says: that can quote the view.
        let standing = standing.transpose().map_err(|_| {
            CliError::Other(format!(
                "{at}/{} has another shape than this medrec reads: run this again after `medrec views write --all`",
                standing::FILE
            ))
        })?;
        Ok(Views {
            events: view("events.json")?,
            bills: view("bills.json")?,
            private: view("private.json")?,
            standing,
        })
    }
}

/// A person's views as the last pass made them.
#[derive(Default)]
pub(crate) struct Before {
    /// Which medrec's, none where there are none.
    pub medrec: Option<String>,
    /// They were made from other files than the folder has.
    pub stale: bool,
    pub views: Views,
}

#[derive(Debug, Default, Serialize)]
pub struct Changes {
    /// The medrec that made the views these are against. None where the folder
    /// has none of the person's: then every private item, event and bill is
    /// counted as added.
    pub against: Option<String>,
    /// Those were made from other files than the folder has.
    pub stale: bool,
    pub private: Private,
    /// Entered in error, by kind.
    pub in_error: Counts,
    /// Conditions, allergies and medicines that a list of current ones has.
    pub current: BTreeMap<&'static str, Moved>,
    /// Events; changed ones have other money.
    pub events: Moved,
    /// Bills; changed ones have another amount due, paid or left.
    pub bills: Moved,
    pub worth_a_call: Moved,
    /// Shares nothing has asked for.
    pub not_billed: Moved,
    pub about_another: about::Counted,
    pub papers: Papers,
    /// The amounts before and after of what changed or went in the bills'
    /// lists, for `reindex --dry-run --amounts-to` alone: never in the
    /// counts.
    #[serde(skip)]
    pub amounts: Vec<Value>,
}

/// The kinds rule A judges by the performer they print, which medrec before
/// 0.9.11 did not.
const PERFORMED: &[&str] = &["result", "report", "immunization"];

#[derive(Debug, Default, Serialize)]
pub struct Private {
    /// Open before, or not there, by kind.
    pub added: Counts,
    /// The rules that make them private.
    pub added_by: Counts,
    /// The questionnaires of them, by kind, where there are several of one.
    pub questionnaires: Counts,
    /// How many kinds of questionnaire there is one of.
    pub questionnaires_one_of_a_kind: usize,
    /// Private before and open now, by kind.
    pub opened: Counts,
    /// Private before and not there now, by kind: one that is about somebody
    /// else, or an event that is another now.
    pub gone: Counts,
    /// Private by what a source gave alone, by kind.
    pub given: Counts,
    /// Of those added, the ones private by their clinician, by kind.
    pub clinician: Counts,
    /// Of those, held by the day of a practice's paper alone, and through a
    /// clinician linked to one.
    pub clinician_day: usize,
    pub clinician_linked: usize,
    /// Of those, the results, reports and immunizations: by the performer
    /// they print (0.9.11 and later).
    pub clinician_performer: usize,
    /// Open with a private part, by kind.
    pub parts: Counts,
}

#[derive(Debug, Default, Serialize)]
pub struct Papers {
    /// Filed before medrec kept every source of a paper (0.9.9).
    pub filed_before: usize,
    /// Those of them another source of which was found.
    pub source_found: usize,
    /// The follow-ups and drugs papers' texts give (0.9.12 and later), by
    /// field: `follow_up`, `drugs`.
    pub fields: Counts,
    /// Of them, those of a private paper.
    pub fields_private_by_paper: Counts,
    /// Those of an open paper that are private by what they say: their lines
    /// are among its private lines.
    pub fields_private_by_content: Counts,
}

/// The first medrec that kept every source of a paper.
const KEEPS_SOURCES: (u32, u32, u32) = (0, 9, 9);
/// What counts as another amount, by list.
const MONEY: [&str; 5] = ["currency", "billed", "allowed", "plan_paid", "you_owe"];
const BILLED: [&str; 6] = [
    "amount_due",
    "claim_you_owe",
    "currency",
    "left",
    "paid_total",
    "settled",
];
const ASKED: [&str; 3] = ["asked", "owed", "currency"];
/// A call's fields by which `changed_by` counts it: those and the figure a
/// source's bill is compared by, where both views have it (0.9.16).
const CALLED: [&str; 4] = ["asked", "asked_in_all", "owed", "currency"];
const SHARE: [&str; 3] = ["you_owe", "currency", "paid_total"];

/// What would change in a person's views, whose index is `was` in the folder
/// and would be `now`, on the day `today`.
pub(crate) fn of(
    p: &Person,
    was: &PersonIndex,
    now: &PersonIndex,
    before: &Before,
    after: &Views,
    today: &str,
) -> Changes {
    let then = &before.views;
    let shown = about::shown(p, now.clone());
    let mut amounts = Vec::new();
    let mut bills = maps(&then.bills["bills"], &after.bills["bills"], &BILLED);
    let call_key = |c: &Value| match (c.get("payment"), c.get("card")) {
        (Some(_), _) => text(c, &["reason", "payment", "claim"]),
        (None, Some(_)) => text(c, &["reason", "card"]),
        (None, None) => text(c, &["reason", "bill"]),
    };
    let share_key = |n: &Value| text(n, &["event", "provider"]);
    {
        let (was, is) = (by_id(&then.bills["bills"]), by_id(&after.bills["bills"]));
        let gone = |id: &str, _: &Value| bill_gone(id, &after.bills);
        why(
            &mut bills,
            &was,
            &is,
            &BILL_RULES,
            &BILLED,
            gone,
            "bills",
            &mut amounts,
        );
    }
    let mut worth_a_call = lists(
        &then.bills["worth_a_call"],
        &after.bills["worth_a_call"],
        // A bill's call is of its bill; a payment's, of its payment and
        // claim, since one payment can be worth several calls.
        |c| (call_key(c), amounts_of(c, &ASKED)),
    );
    {
        let was = by_key(&then.bills["worth_a_call"], call_key);
        let is = by_key(&after.bills["worth_a_call"], call_key);
        let gone = |_: &str, c: &Value| call_gone(c, &after.bills);
        why(
            &mut worth_a_call,
            &was,
            &is,
            &CALLED,
            &CALLED,
            gone,
            "worth_a_call",
            &mut amounts,
        );
    }
    let mut not_billed = lists(&then.bills["not_billed"], &after.bills["not_billed"], |n| {
        (share_key(n), amounts_of(n, &SHARE))
    });
    {
        let was = by_key(&then.bills["not_billed"], share_key);
        let is = by_key(&after.bills["not_billed"], share_key);
        let gone = |_: &str, n: &Value| share_gone(n, &after.bills, &after.events);
        why(
            &mut not_billed,
            &was,
            &is,
            &SHARE,
            &SHARE,
            gone,
            "not_billed",
            &mut amounts,
        );
    }
    Changes {
        against: before.medrec.clone(),
        stale: before.stale,
        private: private(was, &shown, &after.events, &then.private, &after.private),
        in_error: in_error(after),
        current: current(was, then, after, today),
        events: lists(&then.events["events"], &after.events["events"], |e| {
            (text(e, &["id"]), amounts_of(&e["money"], &MONEY))
        }),
        bills,
        worth_a_call,
        not_billed,
        about_another: about::counted(p, now),
        papers: papers(was, now, &after.private),
        amounts,
    }
}

fn text(v: &Value, keys: &[&str]) -> String {
    let of = keys.iter().map(|k| v[*k].as_str().unwrap_or_default());
    of.collect::<Vec<_>>().join("|")
}

fn amounts_of(v: &Value, keys: &[&str]) -> Vec<Value> {
    keys.iter().map(|k| v[*k].clone()).collect()
}

/// Each of a list by what it is called, with what can be otherwise of it.
fn lists(then: &Value, now: &Value, of: impl Fn(&Value) -> (String, Vec<Value>)) -> Moved {
    let each = |v: &Value| -> BTreeMap<String, Vec<Value>> {
        v.as_array().into_iter().flatten().map(&of).collect()
    };
    moved(&each(then), &each(now))
}

fn maps(then: &Value, now: &Value, keys: &[&str]) -> Moved {
    let each = |v: &Value| -> BTreeMap<String, Vec<Value>> {
        let of = v.as_object().into_iter().flatten();
        of.map(|(id, x)| (id.clone(), amounts_of(x, keys)))
            .collect()
    };
    moved(&each(then), &each(now))
}

fn moved(then: &BTreeMap<String, Vec<Value>>, now: &BTreeMap<String, Vec<Value>>) -> Moved {
    let without = |a: &BTreeMap<String, Vec<Value>>, b: &BTreeMap<String, Vec<Value>>| {
        a.keys().filter(|k| !b.contains_key(*k)).count()
    };
    let changed = |(k, v): &(&String, &Vec<Value>)| then.get(*k).is_some_and(|was| was != *v);
    Moved {
        added: without(now, then),
        removed: without(then, now),
        changed: now.iter().filter(changed).count(),
        ..Moved::default()
    }
}

/// The fields of a bill a rule sets, beside those that count as changed:
/// the claim and event a payment or a bill is matched to (0.9.13, events
/// together), an amount due inferred (0.9.13), a conflict (0.9.13) and the later bill that replaces it
/// (0.12.0).
const BILL_RULES: [&str; 11] = [
    "amount_due",
    "claim_you_owe",
    "currency",
    "left",
    "paid_total",
    "settled",
    "claim",
    "event",
    "amount_due_from",
    "conflict",
    "superseded_by",
];

/// The money fields of a row, of those `fields`.
fn money_of(v: &Value, fields: &[&str]) -> Value {
    let of = fields.iter().filter(|f| MONEY_FIELDS.contains(f));
    Value::Object(of.map(|f| (f.to_string(), v[*f].clone())).collect())
}

/// Which fields hold an amount or say whether it is settled.
const MONEY_FIELDS: [&str; 11] = [
    "amount_due",
    "claim_you_owe",
    "left",
    "paid_total",
    "settled",
    "you_owe",
    "asked",
    "owed",
    "currency",
    "billed",
    "asked_in_all",
];

fn by_id(v: &Value) -> BTreeMap<String, &Value> {
    let of = v.as_object().into_iter().flatten();
    of.map(|(id, x)| (id.clone(), x)).collect()
}

fn by_key(v: &Value, key: impl Fn(&Value) -> String) -> BTreeMap<String, &Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| (key(x), x))
        .collect()
}

/// Fill a list's `changed_by` and `removed_by`, and keep the amounts of
/// what changed or went in `amounts` (with no id or name).
#[allow(clippy::too_many_arguments)]
fn why(
    moved: &mut Moved,
    was: &BTreeMap<String, &Value>,
    is: &BTreeMap<String, &Value>,
    fields: &[&str],
    money: &[&str],
    gone: impl Fn(&str, &Value) -> String,
    list: &str,
    amounts: &mut Vec<Value>,
) {
    for (k, then) in was {
        let Some(now) = is.get(k) else {
            let reason = gone(k, then);
            *moved.removed_by.entry(reason.clone()).or_default() += 1;
            amounts.push(serde_json::json!({
                "list": list, "removed_by": reason, "before": money_of(then, money),
            }));
            continue;
        };
        // A field an older medrec did not write has not changed.
        let differ: Vec<&str> = fields
            .iter()
            .copied()
            .filter(|f| then[*f] != now[*f])
            .filter(|f| !(*f == "asked_in_all" && then.get(*f).is_none()))
            .collect();
        for f in &differ {
            *moved.changed_by.entry(f.to_string()).or_default() += 1;
        }
        if !differ.is_empty() {
            amounts.push(serde_json::json!({
                "list": list, "changed_by": differ,
                "before": money_of(then, money), "after": money_of(now, money),
            }));
        }
    }
}

/// What became of a bill no longer listed: a paper now a statement of a
/// source's bill, or gone.
fn bill_gone(id: &str, now: &Value) -> String {
    let of = now["bills"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values());
    let mut papers = of.flat_map(|b| b["papers"].as_array().into_iter().flatten());
    match papers.any(|p| p.as_str() == Some(id)) {
        true => "statement_of_a_source_bill".into(),
        false => "gone".into(),
    }
}

/// What became of a call no longer worth making: its reason, and whether
/// its bill is now settled or gone.
fn call_gone(c: &Value, now: &Value) -> String {
    let reason = c["reason"].as_str().unwrap_or("call");
    // A desk copay's `bill` is its receipt, never a bill.
    let state = match c["bill"].as_str() {
        _ if reason == "desk_copay" => "",
        None => "",
        Some(b) => match &now["bills"][b] {
            Value::Null => ": bill gone",
            v if v["settled"] == true => ": bill settled",
            _ => ": bill otherwise",
        },
    };
    format!("{reason}{state}")
}

/// What became of a share no longer counted as not billed: a bill now asks
/// for it, its event is gone, or it is paid or met.
fn share_gone(n: &Value, now: &Value, events: &Value) -> String {
    let Some(event) = n["event"].as_str() else {
        return "met".into();
    };
    // A bill asks for it when it meets one of its claims, or is of its event
    // and from its provider.
    let claims: Vec<&Value> = n["claims"].as_array().into_iter().flatten().collect();
    let provider = n["provider"].as_str();
    let asks = |b: &Value| {
        claims.contains(&&b["claim"])
            || (b["event"].as_str() == Some(event)
                && provider
                    .zip(b["organization"].as_str())
                    .is_some_and(|(p, o)| crate::events::same_org(p, o)))
    };
    let mut bills = now["bills"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values());
    if bills.any(asks) {
        return "billed".into();
    }
    let mut there = events["events"].as_array().into_iter().flatten();
    match there.any(|e| e["id"].as_str() == Some(event)) {
        true => "paid_or_met".into(),
        false => "event_gone".into(),
    }
}

/// The kinds of a person's items, by id.
struct Kinds<'a> {
    records: BTreeMap<&'a str, &'a Record>,
    documents: BTreeMap<&'a str, &'a Document>,
}

impl<'a> Kinds<'a> {
    fn of(each: &[&'a PersonIndex]) -> Kinds<'a> {
        let records = each.iter().flat_map(|i| &i.records);
        let documents = each.iter().flat_map(|i| &i.documents);
        Kinds {
            records: records.map(|r| (r.id.as_str(), r)).collect(),
            documents: documents.map(|d| (d.id.as_str(), d)).collect(),
        }
    }

    fn of_item(&self, list: &str, id: &str) -> String {
        let record = || self.records.get(id).map_or("record", |r| &r.kind);
        match list {
            "records" => record().to_string(),
            list => list.trim_end_matches('s').replace("studie", "study"),
        }
    }

    /// The kind of a part's item.
    fn of_part(&self, id: &str) -> String {
        match id {
            id if self.records.contains_key(id) => self.of_item("records", id),
            id if id.starts_with("d_") => "document".into(),
            _ => "event".into(),
        }
    }

    fn questionnaire(&self, list: &str, id: &str) -> Option<&'static str> {
        let of = match list {
            "records" => {
                let r = self.records.get(id)?;
                questionnaires::asked_by(r).first().copied()
            }
            "documents" => questionnaires::of(self.documents.get(id)?.title.as_deref()?, None),
            _ => None,
        };
        of.map(|q| q.kind)
    }
}

const PRIVATE: [&str; 4] = ["records", "documents", "events", "studies"];

fn private(
    was: &PersonIndex,
    shown: &PersonIndex,
    events: &Value,
    then: &Value,
    now: &Value,
) -> Private {
    let kinds = Kinds::of(&[was, shown]);
    let mut there: BTreeSet<&str> = BTreeSet::new();
    there.extend(shown.records.iter().map(|r| r.id.as_str()));
    there.extend(shown.documents.iter().map(|d| d.id.as_str()));
    there.extend(shown.studies.iter().map(|s| s.id.as_str()));
    for list in ["events", "events_in_error"] {
        let of = events[list].as_array().into_iter().flatten();
        there.extend(of.filter_map(|e| e["id"].as_str()));
    }
    let mut out = Private::default();
    let one = |counts: &mut Counts, kind: String| *counts.entry(kind).or_default() += 1;
    for list in PRIVATE {
        for (id, why) in now[list].as_object().into_iter().flatten() {
            let kind = kinds.of_item(list, id);
            if why["given"] == true {
                one(&mut out.given, kind.clone());
            }
            if then[list].get(id).is_some() {
                continue;
            }
            one(&mut out.added, kind.clone());
            let from = why["from"].as_str().unwrap_or("household");
            one(&mut out.added_by, from.to_string());
            if from == "clinician" {
                one(&mut out.clinician, kind.clone());
                if PERFORMED.contains(&kind.as_str()) {
                    out.clinician_performer += 1;
                }
                match why["learned"].as_str() {
                    Some("day") => out.clinician_day += 1,
                    Some("linked") => out.clinician_linked += 1,
                    _ => {}
                }
            }
            if let Some(q) = kinds.questionnaire(list, id) {
                one(&mut out.questionnaires, q.to_string());
            }
        }
        for id in then[list].as_object().into_iter().flat_map(|m| m.keys()) {
            if now[list].get(id).is_none() {
                let to = match there.contains(id.as_str()) {
                    true => &mut out.opened,
                    false => &mut out.gone,
                };
                one(to, kinds.of_item(list, id));
            }
        }
    }
    for id in now["parts"].as_object().into_iter().flat_map(|m| m.keys()) {
        one(&mut out.parts, kinds.of_part(id));
    }
    let alone = out.questionnaires.values().filter(|n| **n == 1).count();
    out.questionnaires.retain(|_, n| *n > 1);
    out.questionnaires_one_of_a_kind = alone;
    out
}

fn in_error(after: &Views) -> Counts {
    let of = after.standing.iter().flat_map(|s| &s.in_error);
    let mut out: Counts = of.map(|(k, ids)| (k.clone(), ids.len())).collect();
    let events = after.events["events_in_error"].as_array();
    out.insert("event".into(), events.map_or(0, Vec::len));
    out.retain(|_, n| *n > 0);
    out
}

/// A list of current ones before 0.9.9 was those whose status is no end.
fn current(
    was: &PersonIndex,
    then: &Views,
    now: &Views,
    today: &str,
) -> BTreeMap<&'static str, Moved> {
    let listed = |v: &Views, kind: &str| -> Option<BTreeSet<String>> {
        let there = |_: &str| true;
        let lines = v.standing.as_ref()?.lists(kind, &there, today).current;
        Some(lines.into_iter().flat_map(|l| l.records).collect())
    };
    let by_status = |kind: &str| -> BTreeSet<String> {
        let of = was.records.iter().filter(|r| r.kind == kind);
        let open = of.filter(|r| !views::is_ended(r.status.as_deref()));
        open.map(|r| r.id.clone()).collect()
    };
    let records: BTreeMap<&str, &Record> = was.records.iter().map(|r| (r.id.as_str(), r)).collect();
    standing::KINDS
        .iter()
        .map(|kind| {
            let was_listed = listed(then, kind).unwrap_or_else(|| by_status(kind));
            let is_listed = listed(now, kind).unwrap_or_default();
            let mut moved = Moved {
                added: is_listed.difference(&was_listed).count(),
                removed: was_listed.difference(&is_listed).count(),
                ..Moved::default()
            };
            for id in was_listed.difference(&is_listed) {
                let source = records.get(id.as_str()).map_or("unknown", |r| source_of(r));
                let why = left_current(now.standing.as_ref(), id, today);
                *moved
                    .removed_by
                    .entry(format!("{source}: {why}"))
                    .or_default() += 1;
            }
            (*kind, moved)
        })
        .collect()
}

/// The CLI that gave a record first, else the kind of its source: never a
/// practice's name.
fn source_of(r: &Record) -> &str {
    let first = r.provenance.first().map(|p| &p.source);
    first.map_or("unknown", |s| s.cli.as_deref().unwrap_or(&s.kind))
}

/// Why a record that was current is not now, by what its words say: a status
/// that ends it (`status_<word>`), refuted, an abatement, a visit's
/// diagnosis, entered in error, on hold, a draft, or ended by its date.
pub(crate) fn left_current(now: Option<&Standings>, id: &str, today: &str) -> String {
    let Some(s) = now else {
        return "no_standing".into();
    };
    if s.in_error.values().any(|ids| ids.iter().any(|i| i == id)) {
        return "in_error".into();
    }
    let Some(r) = s.records.get(id) else {
        return "gone".into();
    };
    // A status as a word alone: a source's own text is never counted by.
    let word = |w: &str| -> String {
        let w = w.to_ascii_lowercase();
        match w.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') && !w.is_empty() {
            true => w,
            false => "other".into(),
        }
    };
    let said = |is: &Is| r.words.iter().find(|w| &w.is == is);
    match r.is {
        Is::Current => match r.until.as_deref() {
            Some(u) if u < today => "ended_by_date".into(),
            _ => "current_not_listed".into(),
        },
        Is::OnHold => "on_hold".into(),
        Is::Draft => "draft".into(),
        Is::Visit => "visit_diagnosis".into(),
        Is::Error => "in_error".into(),
        Is::Refuted => match said(&Is::Refuted).and_then(|w| w.verification.as_deref()) {
            Some(v) if word(v) == "refuted" => "verification_refuted".into(),
            _ => "status_refuted".into(),
        },
        Is::Ended => match said(&Is::Ended) {
            Some(w) => match (&w.status, &w.abatement, &w.end) {
                (Some(st), _, _) => format!("status_{}", word(st)),
                (None, Some(_), _) => "abatement".into(),
                (None, None, Some(_)) => "ended_by_date".into(),
                _ => "ended".into(),
            },
            None => "ended".into(),
        },
    }
}

fn papers(was: &PersonIndex, now: &PersonIndex, private: &Value) -> Papers {
    let sources = |idx: &PersonIndex| -> BTreeMap<String, usize> {
        let of = idx.documents.iter();
        of.map(|d| (d.id.clone(), d.provenances().count()))
            .collect()
    };
    let before = sources(was);
    let filed_before = now
        .documents
        .iter()
        .filter(|d| version(&d.provenance.filed_by).is_none_or(|v| v < KEEPS_SOURCES));
    let mut out = Papers::default();
    for d in filed_before {
        out.filed_before += 1;
        let had = before.get(&d.id).copied().unwrap_or_default();
        out.source_found += usize::from(d.provenances().count() > had);
    }
    for d in &now.documents {
        let Some(f) = &d.fields else { continue };
        let by_paper = private["documents"].get(&d.id).is_some();
        let places: Vec<crate::parts::Place> = private["parts"][&d.id]["text"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| serde_json::from_value(p.clone()).ok())
            .collect();
        let each = [
            (
                "follow_up",
                f.follow_up.iter().map(|x| &x.lines).collect::<Vec<_>>(),
            ),
            ("drugs", f.drugs.iter().map(|x| &x.lines).collect()),
        ];
        for (field, lines) in each {
            for lines in lines {
                *out.fields.entry(field.into()).or_default() += 1;
                let to = match by_paper {
                    true => &mut out.fields_private_by_paper,
                    false if crate::paper::left_out(lines, &places) => {
                        &mut out.fields_private_by_content
                    }
                    false => continue,
                };
                *to.entry(field.into()).or_default() += 1;
            }
        }
    }
    out
}

/// The version of `medrec X.Y.Z`.
fn version(filed_by: &str) -> Option<(u32, u32, u32)> {
    let mut of = filed_by.strip_prefix("medrec ")?.split('.');
    let mut next = || of.next()?.parse().ok();
    Some((next()?, next()?, next()?))
}

impl Changes {
    /// As a person reads them, a line for each that is not as it was.
    pub fn lines(&self) -> Vec<String> {
        let counts = |of: &Counts| -> Option<String> {
            let each: Vec<String> = of.iter().map(|(k, n)| format!("{n} {k}")).collect();
            (!each.is_empty()).then(|| each.join(", "))
        };
        let moved = |m: &Moved| -> Option<String> {
            let each = [
                (m.added, "more"),
                (m.removed, "fewer"),
                (m.changed, "otherwise"),
            ];
            let each = each.iter().filter(|(n, _)| *n > 0);
            let each: Vec<String> = each.map(|(n, how)| format!("{n} {how}")).collect();
            let mut line: Vec<String> = Vec::new();
            if !each.is_empty() {
                line.push(each.join(", "));
            }
            for (of, by) in [("fewer", &m.removed_by), ("otherwise", &m.changed_by)] {
                let why: Vec<String> = by.iter().map(|(k, n)| format!("{n} {k}")).collect();
                if !why.is_empty() {
                    line.push(format!("{of} by {}", why.join(", ")));
                }
            }
            (!line.is_empty()).then(|| line.join("; "))
        };
        let p = &self.private;
        let (about, papers) = (&self.about_another, &self.papers);
        let some = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}"));
        let mut asked = counts(&p.questionnaires);
        if let Some(alone) = some(p.questionnaires_one_of_a_kind, "of a kind there is one of") {
            asked = Some(
                asked
                    .into_iter()
                    .chain([alone])
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        let filed_before = (papers.filed_before > 0).then(|| {
            format!(
                "{}, and another source was found of {}",
                papers.filed_before, papers.source_found
            )
        });
        let fields = [
            ("papers' fields read", &papers.fields),
            (
                "of them private by their paper",
                &papers.fields_private_by_paper,
            ),
            (
                "of them private by what they say",
                &papers.fields_private_by_content,
            ),
        ];
        let fields: Vec<(&str, Option<String>)> =
            fields.into_iter().map(|(k, c)| (k, counts(c))).collect();
        let of_about = [
            some(about.said, "by what their source says"),
            some(about.by_age, "by the person's age"),
            some(about.listing, "panels and reports that list no other"),
            some(about.documents, "papers"),
        ];
        let of_about: Vec<String> = of_about.into_iter().flatten().collect();
        let mut out = vec![
            ("private, more", counts(&p.added)),
            ("their rules", counts(&p.added_by)),
            ("by their clinician", counts(&p.clinician)),
            (
                "of them by the day of a practice's paper alone",
                some(p.clinician_day, "items"),
            ),
            (
                "of them through a clinician linked to a practice",
                some(p.clinician_linked, "items"),
            ),
            (
                "of them by the performer of a result, a report or an immunization",
                some(p.clinician_performer, "items"),
            ),
            ("their questionnaires", asked),
            ("private before, open now", counts(&p.opened)),
            ("private before, not there now", counts(&p.gone)),
            ("private by what a source gave alone", counts(&p.given)),
            ("open with a private part", counts(&p.parts)),
            ("entered in error", counts(&self.in_error)),
        ];
        let current = self.current.iter();
        let current: Vec<(String, Option<String>)> = current
            .map(|(kind, m)| (format!("current, {kind}"), moved(m)))
            .collect();
        out.extend(current.iter().map(|(k, m)| (k.as_str(), m.clone())));
        out.extend([
            ("events", moved(&self.events)),
            ("bills", moved(&self.bills)),
            ("worth a call", moved(&self.worth_a_call)),
            ("not billed yet", moved(&self.not_billed)),
            (
                "about another person",
                (!of_about.is_empty()).then(|| of_about.join(", ")),
            ),
            (
                "papers filed before medrec kept every source of one",
                filed_before,
            ),
        ]);
        out.extend(fields);
        let each = out.into_iter();
        each.filter_map(|(what, n)| Some(format!("{what}: {}", n?)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standing::{Is, Standing};
    use serde_json::json;

    const PID: &str = "p_exampleaaaaaaaaaaaaa";

    fn person() -> Person {
        serde_json::from_value(json!({
            "id": PID, "name": "Robin Example", "folder": "Robin Example", "adult": true,
            "created_at": "2024-01-02T00:00:00Z"
        }))
        .unwrap()
    }

    fn index(records: Value) -> PersonIndex {
        let mut idx = PersonIndex::new(PID);
        idx.records = serde_json::from_value(records).unwrap();
        idx
    }

    fn result(id: &str, name: &str) -> Value {
        json!({"id": id, "kind": "result", "key": id, "display": name, "fields": {},
               "provenance": []})
    }

    fn views(private: Value) -> Views {
        Views {
            private,
            ..Views::default()
        }
    }

    /// Two calls of one payment, of two claims, are two calls.
    #[test]
    fn a_payments_calls_are_each_of_their_claim() {
        let was = index(json!([]));
        let call = |claim: &str| {
            json!({"reason": "subscription_and_share", "payment": "r_pay", "claim": claim,
                   "asked": "60.00", "owed": "15.00", "currency": "USD"})
        };
        let mut after = views(json!({}));
        after.events = json!({"events": []});
        after.bills = json!({"bills": {}, "worth_a_call": [call("r_one"), call("r_two")]});
        let c = of(
            &person(),
            &was,
            &was,
            &Before::default(),
            &after,
            "2024-06-01",
        );
        assert_eq!(c.worth_a_call.added, 2);
    }

    /// What is private no more is open where it still is, and else gone.
    #[test]
    fn what_was_private_is_open_or_gone() {
        let was = index(json!([result("r_one", "Sodium"), result("r_two", "Iron")]));
        let now = index(json!([result("r_one", "Sodium")]));
        let why = json!({"area": "household", "from": "household"});
        let before = Before {
            views: views(json!({
                "records": {"r_one": why, "r_two": why}, "events": {"e_one": why}
            })),
            ..Before::default()
        };
        let mut after = views(json!({}));
        after.events = json!({"events": []});
        let c = of(&person(), &was, &now, &before, &after, "2024-06-01");
        assert_eq!(c.private.opened, Counts::from([("result".into(), 1)]));
        let gone = [("event".to_string(), 1), ("result".to_string(), 1)];
        assert_eq!(c.private.gone, Counts::from(gone));
        assert!(c.private.added.is_empty() && c.against.is_none() && !c.stale);
        // An event that is there is open.
        after.events = json!({"events": [{"id": "e_one"}]});
        let c = of(&person(), &was, &now, &before, &after, "2024-06-01");
        assert_eq!(c.private.opened.get("event"), Some(&1));
    }

    /// A kind of questionnaire there is one of is not named, also when that is
    /// the only one.
    #[test]
    fn a_questionnaire_of_a_kind_there_is_one_of_is_not_named() {
        let names = [
            ("r_one", "PHQ-9 total score"),
            ("r_two", "PHQ-2 total score"),
            ("r_three", "GAD-7 total score"),
        ];
        let idx = index(
            names
                .map(|(id, name)| result(id, name))
                .into_iter()
                .collect(),
        );
        let count = |ids: &[&str]| {
            let why = json!({"area": "mental_health", "from": "test"});
            let records: serde_json::Map<String, Value> =
                ids.iter().map(|id| (id.to_string(), why.clone())).collect();
            let after = views(json!({"records": records}));
            of(
                &person(),
                &idx,
                &idx,
                &Before::default(),
                &after,
                "2024-06-01",
            )
            .private
        };
        let all = count(&["r_one", "r_two", "r_three"]);
        assert_eq!(all.added, Counts::from([("result".into(), 3)]));
        assert_eq!(all.questionnaires, Counts::from([("depression".into(), 2)]));
        assert_eq!(all.questionnaires_one_of_a_kind, 1);
        let one = count(&["r_three"]);
        assert!(one.questionnaires.is_empty());
        assert_eq!(one.questionnaires_one_of_a_kind, 1);
    }

    /// What of two lists is in one alone, and what is otherwise in both.
    #[test]
    fn money_moves_by_what_an_amount_is_called() {
        let mut then = views(json!({}));
        then.bills = json!({"bills": {
            "d_one": {"amount_due": "10.00", "left": "10.00"},
            "d_two": {"amount_due": "5.00"}, "d_four": {"amount_due": "7.00"}
        }});
        let mut after = views(json!({}));
        after.bills = json!({"bills": {
            "d_one": {"amount_due": "10.00", "left": "4.00"},
            "d_three": {"amount_due": "5.00"}, "d_four": {"amount_due": "7.00"}
        }});
        let before = Before {
            medrec: Some("0.9.5".into()),
            stale: true,
            views: then,
        };
        let idx = index(json!([]));
        let c = of(&person(), &idx, &idx, &before, &after, "2024-06-01");
        let one = Moved {
            added: 1,
            removed: 1,
            changed: 1,
            removed_by: Counts::from([("gone".into(), 1)]),
            changed_by: Counts::from([("left".into(), 1)]),
        };
        assert_eq!(c.bills, one);
        // Their amounts, apart from the counts, with no id.
        assert_eq!(
            c.amounts,
            vec![
                json!({"list": "bills", "changed_by": ["left"],
                       "before": {"amount_due": "10.00", "left": "10.00", "claim_you_owe": null,
                                  "paid_total": null, "settled": null, "currency": null},
                       "after": {"amount_due": "10.00", "left": "4.00", "claim_you_owe": null,
                                 "paid_total": null, "settled": null, "currency": null}}),
                json!({"list": "bills", "removed_by": "gone",
                       "before": {"amount_due": "5.00", "claim_you_owe": null, "left": null,
                                  "paid_total": null, "settled": null, "currency": null}}),
            ]
        );
        assert!(serde_json::to_value(&c).unwrap().get("amounts").is_none());
        assert_eq!((c.against.as_deref(), c.stale), (Some("0.9.5"), true));
        assert_eq!(c.events, Moved::default());
    }

    /// Whether one has ended by its date is of the day it is asked on.
    #[test]
    fn what_is_current_is_of_the_day() {
        let taken = Standing {
            kind: "medication".into(),
            is: Is::Current,
            line: "~iron".into(),
            until: Some("2024-06-01".into()),
            until_of: None,
            differs: false,
            differs_after: None,
            filled: Vec::new(),
            words: Vec::new(),
            unheard: Vec::new(),
        };
        let in_error = vec!["r_two".to_string(), "r_three".to_string()];
        let standings = Standings {
            schema: "medrec-standing/v1".into(),
            person: PID.into(),
            sources: Vec::new(),
            order: BTreeMap::from([("medication".into(), vec!["r_one".into()])]),
            records: BTreeMap::from([("r_one".into(), taken)]),
            in_error: BTreeMap::from([("result".into(), in_error)]),
            no_problem_list: Vec::new(),
        };
        let after = Views {
            standing: Some(standings),
            ..Views::default()
        };
        let idx = index(json!([]));
        let on = |day: &str| {
            let c = of(&person(), &idx, &idx, &Before::default(), &after, day);
            (
                c.current["medication"].added,
                c.in_error.get("result").copied(),
            )
        };
        assert_eq!(on("2024-05-31"), (1, Some(2)));
        assert_eq!(on("2024-06-02"), (0, Some(2)));
    }

    /// A record no longer current is counted by its source and by what its
    /// words say.
    #[test]
    fn what_leaves_a_current_list_is_counted_by_why() {
        let condition = |id: &str| {
            json!({"id": id, "kind": "condition", "key": id, "display": "Example",
                   "status": "active", "fields": {},
                   "provenance": [{"source": {"kind": "provider", "cli": "examplecli"},
                                   "method": "fhir", "filed_at": "2024-01-02T00:00:00Z", "filed_by": "medrec 0.9.5"}]})
        };
        let was = index(json!([
            condition("r_visit"),
            condition("r_resolved"),
            condition("r_refuted"),
            condition("r_abated"),
            condition("r_error"),
            condition("r_gone")
        ]));
        let said = |is: Is, status: Option<&str>, verification: Option<&str>, abatement: bool| {
            crate::standing::Said {
                source: 0,
                read: None,
                is,
                status: status.map(str::to_string),
                verification: verification.map(str::to_string),
                abatement: abatement.then(|| "2024-03-01".to_string()),
                end: None,
                end_of: None,
            }
        };
        let standing = |is: Is, word: crate::standing::Said| Standing {
            kind: "condition".into(),
            is,
            line: "~example".into(),
            until: None,
            until_of: None,
            differs: false,
            differs_after: None,
            filled: Vec::new(),
            words: vec![word],
            unheard: Vec::new(),
        };
        let records = BTreeMap::from([
            (
                "r_visit".into(),
                standing(Is::Visit, said(Is::Visit, Some("active"), None, false)),
            ),
            (
                "r_resolved".into(),
                standing(Is::Ended, said(Is::Ended, Some("resolved"), None, false)),
            ),
            (
                "r_refuted".into(),
                standing(
                    Is::Refuted,
                    said(Is::Refuted, Some("active"), Some("refuted"), false),
                ),
            ),
            (
                "r_abated".into(),
                standing(Is::Ended, said(Is::Ended, None, None, true)),
            ),
        ]);
        let after = Views {
            standing: Some(Standings {
                schema: "medrec-standing/v1".into(),
                person: PID.into(),
                sources: vec![Some("Example Clinic".into())],
                order: BTreeMap::new(),
                records,
                in_error: BTreeMap::from([("condition".into(), vec!["r_error".to_string()])]),
                no_problem_list: Vec::new(),
            }),
            ..Views::default()
        };
        let c = of(
            &person(),
            &was,
            &was,
            &Before::default(),
            &after,
            "2024-06-01",
        );
        let why = &c.current["condition"].removed_by;
        assert_eq!(
            why,
            &Counts::from([
                ("examplecli: abatement".into(), 1),
                ("examplecli: gone".into(), 1),
                ("examplecli: in_error".into(), 1),
                ("examplecli: status_resolved".into(), 1),
                ("examplecli: verification_refuted".into(), 1),
                ("examplecli: visit_diagnosis".into(), 1),
            ])
        );
        // A source's name is never among them.
        assert!(!serde_json::to_string(&c)
            .unwrap()
            .contains("Example Clinic"));
        assert!(c
            .lines()
            .iter()
            .any(|l| l.contains("fewer by 1 examplecli: abatement")));
    }

    /// A call or a share no longer listed is counted by what became of it.
    #[test]
    fn a_call_or_share_that_goes_is_counted_by_what_became_of_it() {
        let mut then = views(json!({}));
        then.bills = json!({
            "bills": {"d_one": {"amount_due": "10.00", "settled": false}},
            "worth_a_call": [{"reason": "paid_more", "bill": "d_one", "asked": "10.00"},
                             {"reason": "desk_copay", "bill": "d_receipt", "asked": "15.00"}],
            "not_billed": [
                {"event": "e_billed", "provider": "Example Clinic", "you_owe": "20.00",
                 "claims": ["r_claimone"]},
                {"event": "e_billed", "provider": "Sample Lab", "you_owe": "8.00",
                 "claims": ["r_claimtwo"]},
                {"event": "e_gone", "provider": "Example Clinic", "you_owe": "5.00"},
            ]
        });
        let mut after = views(json!({}));
        after.bills = json!({
            "bills": {"d_one": {"amount_due": "10.00", "settled": true},
                      "d_two": {"amount_due": "20.00", "event": "e_billed",
                                "organization": "Example Clinic Group"}},
            "worth_a_call": [], "not_billed": []
        });
        after.events = json!({"events": [{"id": "e_billed"}]});
        let before = Before {
            medrec: Some("0.9.5".into()),
            stale: false,
            views: then,
        };
        let idx = index(json!([]));
        let c = of(&person(), &idx, &idx, &before, &after, "2024-06-01");
        assert_eq!(
            c.worth_a_call.removed_by,
            Counts::from([
                ("desk_copay".into(), 1),
                ("paid_more: bill settled".into(), 1)
            ])
        );
        // Another provider's share of the same visit is not billed by its bill.
        assert_eq!(
            c.not_billed.removed_by,
            Counts::from([
                ("billed".into(), 1),
                ("event_gone".into(), 1),
                ("paid_or_met".into(), 1)
            ])
        );
        assert_eq!(c.bills.changed_by, Counts::from([("settled".into(), 1)]));
        let text = serde_json::to_string(&c).unwrap();
        assert!(
            !text.contains("Example Clinic") && !text.contains("20.00"),
            "{text}"
        );
    }

    /// A bill matched to another claim with the same amounts has a line too.
    #[test]
    fn a_line_says_what_only_a_rule_moved() {
        let mut then = views(json!({}));
        then.bills = json!({"bills": {"d_one": {"amount_due": "10.00", "claim": "r_a"}}});
        let mut after = views(json!({}));
        after.bills = json!({"bills": {"d_one": {"amount_due": "10.00", "claim": "r_b"}}});
        let before = Before {
            medrec: Some("0.9.5".into()),
            stale: false,
            views: then,
        };
        let idx = index(json!([]));
        let c = of(&person(), &idx, &idx, &before, &after, "2024-06-01");
        assert_eq!(c.bills.changed, 0);
        assert_eq!(c.bills.changed_by, Counts::from([("claim".into(), 1)]));
        let lines = c.lines();
        assert!(
            lines.iter().any(|l| l.ends_with(": otherwise by 1 claim")),
            "{lines:?}"
        );
    }

    /// What a source's bill's call is compared by counts as changed where
    /// both views have it, and goes to the amounts.
    #[test]
    fn a_calls_figure_in_all_is_counted_where_both_have_it() {
        let call = |in_all: Option<&str>| {
            let mut c = json!({"reason": "asks_more", "bill": "r_one", "asked": "10.00",
                               "owed": "30.00", "currency": "USD"});
            if let Some(a) = in_all {
                c["asked_in_all"] = json!(a);
            }
            json!({"bills": {}, "worth_a_call": [c]})
        };
        let count = |then: Option<&str>, now: Option<&str>| {
            let mut was = views(json!({}));
            was.bills = call(then);
            let mut after = views(json!({}));
            after.bills = call(now);
            let before = Before {
                medrec: Some("0.9.15".into()),
                stale: false,
                views: was,
            };
            let idx = index(json!([]));
            of(&person(), &idx, &idx, &before, &after, "2024-06-01")
        };
        let c = count(Some("40.00"), Some("50.00"));
        assert_eq!(
            c.worth_a_call.changed_by,
            Counts::from([("asked_in_all".into(), 1)])
        );
        assert_eq!(c.amounts[0]["after"]["asked_in_all"], "50.00");
        // Views of 0.9.15 have no such figure: that is not a change.
        assert!(count(None, Some("50.00"))
            .worth_a_call
            .changed_by
            .is_empty());
    }

    #[test]
    fn a_version_is_read_of_what_filed_a_paper() {
        assert_eq!(version("medrec 0.9.5"), Some((0, 9, 5)));
        assert!(version("medrec 0.9.10") > version("medrec 0.9.9"));
        assert_eq!(version("medrec"), None);
        assert_eq!(version("another 1.2.3"), None);
    }
}
