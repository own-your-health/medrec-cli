//! Bills (`views/<person id>/bills.json`, `medrec-bills/v1`): each bill
//! with the claim and event it bills, what was paid against it (receipts,
//! and payments the household marked), whether it is settled, the bills and
//! desk payments worth a call, and the shares the claims say are owed that
//! no bill or payment has met yet. Built from the person's documents, their
//! events (`crate::events`) and the payments in their `marks.json`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::claims::{decimal, units};
use crate::events::same_org;
use crate::marks::{failed, Failed, READ, RECORDS, WRITE};
use crate::model::{Amount, Document, Person, PersonIndex, PersonText, Record};
use crate::plans::Plan;
use crate::standing;

pub const SCHEMA: &str = "medrec-bills/v1";
/// How long after a bill's date a receipt can be its payment.
const RECEIPT_DAYS: i64 = 120;

/// A payment the household marked on a bill: "Paid".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payment {
    pub id: String,
    /// The bill (`d_…`).
    pub document: String,
    /// `YYYY-MM-DD`.
    pub on: String,
    pub amount: Amount,
    pub at: String,
    /// Who marked it, as shown (a request's `requested_by`, never trusted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The `_requests/` id it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

/// A payment the household took back (`marks.json` `payments_undone`), by
/// the request it came from: served again, that request records none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undone {
    pub request: String,
    pub at: String,
    /// What a later medrec writes here, kept as it is.
    #[serde(flatten)]
    pub other: serde_json::Map<String, Value>,
}

/// What became of a payment to mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marked {
    Recorded(Payment),
    Already(Payment),
    /// Its request recorded it before, and the household took it back.
    TakenBack,
}

/// A bill's own facts, from its document and statement.
struct Bill<'a> {
    doc: &'a Document,
    date: Option<String>,
    due: Option<(i128, String)>,
    copies: Vec<String>,
}

impl Bill<'_> {
    fn papers(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.doc.id.as_str()).chain(self.copies.iter().map(String::as_str))
    }
}

/// Each statement of these papers once, its later copies listed with it.
fn bills_of(docs: &[Document]) -> Vec<Bill<'_>> {
    docs.iter()
        .filter(|d| d.doc_type.as_deref() == Some("bill") && d.same_statement_as.is_none())
        .map(|d| Bill {
            doc: d,
            date: d
                .statement
                .as_ref()
                .and_then(|s| s.statement_date.clone())
                .or_else(|| d.date.clone()),
            due: d
                .statement
                .as_ref()
                .and_then(|s| s.amount_due.as_ref())
                .and_then(amount_units),
            copies: docs
                .iter()
                .filter(|c| c.same_statement_as.as_deref() == Some(d.id.as_str()))
                .map(|c| c.id.clone())
                .collect(),
        })
        .collect()
}

/// What became of a person's paper or claim entered in error.
#[derive(Serialize)]
#[serde(tag = "as", rename_all = "snake_case")]
enum Gone<'a> {
    /// A bill every paper of which is, and the payments on it, which pay
    /// nothing else.
    Bill {
        #[serde(skip_serializing_if = "Vec::is_empty")]
        not_applied: Vec<Value>,
    },
    /// Another paper of a bill.
    Copy {
        bill: &'a str,
    },
    Receipt,
    Claim,
}

fn amount_units(a: &Amount) -> Option<(i128, String)> {
    Some((units(&a.amount)?, a.currency.clone()))
}

fn day(s: &str) -> Option<i64> {
    crate::events::day(s)
}

/// An event member's field as text.
fn s<'a>(m: &'a Value, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str)
}

/// The amount a claim member says is owed, in units.
fn owed(m: &Value) -> Option<i128> {
    s(m, "you_owe").and_then(units)
}

fn currency_of(ev: &Value) -> String {
    ev.pointer("/money/currency")
        .and_then(Value::as_str)
        .unwrap_or("USD")
        .to_string()
}

fn claims_of(ev: &Value) -> impl Iterator<Item = &Value> {
    ev.get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| s(m, "kind") == Some("claim") && m.get("record").is_some())
}

fn holds(ev: &Value, doc: &str) -> Option<Value> {
    ev.get("members")
        .and_then(Value::as_array)?
        .iter()
        .find(|m| {
            s(m, "document") == Some(doc)
                || m.get("copies")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|x| x.as_str() == Some(doc)))
        })
        .cloned()
}

/// Whether two papers come from one biller: the same organization, or the
/// same account number where both give one.
fn same_biller(a: &Document, b: &Document) -> bool {
    let account = |d: &Document| d.statement.as_ref().and_then(|s| s.account.clone());
    if let (Some(x), Some(y)) = (account(a), account(b)) {
        return crate::bill::same_account(&x, &y);
    }
    match (a.organization.as_deref(), b.organization.as_deref()) {
        (Some(x), Some(y)) => same_org(x, y),
        _ => false,
    }
}

/// Whether a later bill asks for an earlier one's balance again, and so
/// stands for it: one account where both give one; else, of one
/// organization, one claim where both have one; else the same amount, or the
/// same visit, unless each is of a visit of its own by more than its date.
/// The organization alone is not enough: a hospital bills each visit apart,
/// and a bill so replaced would hide what it still asks.
fn replaces(later: &Placed, earlier: &Placed) -> bool {
    let account = |p: &Placed| p.doc.statement.as_ref().and_then(|s| s.account.clone());
    if let (Some(x), Some(y)) = (account(later), account(earlier)) {
        return crate::bill::same_account(&x, &y);
    }
    if !same_biller(later.doc, earlier.doc) {
        return false;
    }
    if let (Some(x), Some(y)) = (&later.claim, &earlier.claim) {
        return x == y;
    }
    let same_event = later.event.is_some() && later.event == earlier.event;
    let apart = !same_event
        && later.event.is_some()
        && earlier.event.is_some()
        && !later.by_date
        && !earlier.by_date;
    let same_due = later.due.is_some() && later.due == earlier.due;
    same_event || same_due && !apart
}

/// Where a bill was put: what [`replaces`] tells two apart by.
struct Placed<'a> {
    doc: &'a Document,
    date: Option<String>,
    due: Option<(i128, String)>,
    event: Option<usize>,
    /// By its date alone.
    by_date: bool,
    claim: Option<String>,
}

/// The pairs of a person's bills that may ask for one balance, by their
/// biller alone: a later bill and an earlier one. Privacy follows them, as
/// one may say again what the other does, whether or not it replaces it.
pub fn may_repeat(idx: &PersonIndex) -> Vec<(String, String)> {
    let mut bills = bills_of(&idx.documents);
    bills.sort_by(|a, b| b.date.cmp(&a.date).then(a.doc.id.cmp(&b.doc.id)));
    let later = |b: &Bill| {
        let mut of = bills.iter();
        of.find(|o| o.doc.id != b.doc.id && o.date > b.date && same_biller(o.doc, b.doc))
            .map(|o| (b.doc.id.clone(), o.doc.id.clone()))
    };
    bills.iter().filter_map(later).collect()
}

fn money(u: i128) -> String {
    decimal(u)
}

/// The bill of these a receipt pays, and whether to the cent.
fn pays<'a>(
    bills: &[&Bill<'a>],
    receipt: &Document,
    paid: &(i128, String),
    on: Option<i64>,
) -> Option<(&'a str, bool)> {
    let cands: Vec<&&Bill> = bills
        .iter()
        .filter(|b| same_biller(b.doc, receipt))
        .filter(|b| match (b.date.as_deref().and_then(day), on) {
            (Some(bd), Some(od)) => bd <= od && od <= bd + RECEIPT_DAYS,
            _ => false,
        })
        .collect();
    let equal: Vec<&&&Bill> = cands
        .iter()
        .filter(|b| b.due.as_ref() == Some(paid))
        .collect();
    match (equal.as_slice(), cands.as_slice()) {
        ([b], _) => Some((b.doc.id.as_str(), true)),
        ([], [b]) => Some((b.doc.id.as_str(), false)),
        _ => None,
    }
}

fn of_receipt(r: &Receipt) -> Value {
    json!({"from": "receipt", "document": r.doc.id, "on": r.on,
           "amount": money(r.paid.0), "currency": r.paid.1})
}

fn of_household(pm: &Payment, u: i128, currency: &str) -> Value {
    json!({"from": "household", "id": pm.id, "on": pm.on,
           "amount": money(u), "currency": currency})
}

/// In the order of a bill's payments.
fn in_order(rows: &mut [Value]) {
    rows.sort_by(|a, b| {
        (s(a, "on"), s(a, "document").or(s(a, "id")))
            .cmp(&(s(b, "on"), s(b, "document").or(s(b, "id"))))
    });
}

/// What a payment of less than a share paid toward it: the claims, what was
/// paid, and where it was paid from (`{from: receipt, document}` or `{from:
/// payment, record}`).
pub(crate) struct Partial {
    pub claims: Vec<String>,
    pub paid: i128,
    pub from: Value,
}

struct Receipt<'a> {
    doc: &'a Document,
    on: Option<String>,
    paid: (i128, String),
    bill: Option<&'a str>,
    /// The bill entered in error it paid.
    lost: Option<&'a str>,
    event: Option<usize>,
}

/// The person's `bills.json` from their index and its texts, their built
/// events (`crate::events::build`) and the payments the household marked.
pub fn build(
    p: &Person,
    idx: &PersonIndex,
    texts: &PersonText,
    events: &Value,
    payments: &[Payment],
) -> Value {
    build_with(p, idx, texts, events, payments, &[], &[])
}

/// [`build`], with the card charges the household read (`marks.json`
/// `cards`, 0.9.20 and later), which pay the visits they equal, and the
/// payment plans they recorded (`plans`, 0.12.0 and later).
pub fn build_with(
    p: &Person,
    idx: &PersonIndex,
    texts: &PersonText,
    events: &Value,
    payments: &[Payment],
    cards: &[crate::cards::Charge],
    plans: &[Plan],
) -> Value {
    let household = Household {
        payments,
        cards,
        plans,
    };
    table(p, &standing::index(idx), idx, texts, events, household)
}

/// What the household said of a person's bills.
#[derive(Clone, Copy, Default)]
struct Household<'a> {
    payments: &'a [Payment],
    cards: &'a [crate::cards::Charge],
    plans: &'a [Plan],
}

/// What a payment a plan found paid: the plan, its bill, and whether it is
/// the one counted.
struct Planned {
    plan: String,
    bill: String,
    counted: bool,
    pending: bool,
}

/// A source's payments that are not gone, with their amounts, and those that
/// are refunded or refund one of them (`refund_of`, the charge's
/// `identifier`), which pay nothing.
#[allow(clippy::type_complexity)]
fn source_payments(records: &[Record]) -> (Vec<(&Record, (i128, String))>, BTreeSet<&str>) {
    let payments: Vec<(&Record, (i128, String))> = records
        .iter()
        .filter(|r| r.kind == "payment" && !record_gone(r))
        .filter_map(|r| Some((r, amount_field(r.fields.get("amount"))?)))
        .collect();
    let text = |r: &Record, k: &str| r.fields.get(k).and_then(Value::as_str).map(str::to_string);
    let mut refunded: BTreeSet<&str> = BTreeSet::new();
    for (r, _) in &payments {
        let Some(of) = text(r, "refund_of") else {
            continue;
        };
        if let Some((q, _)) = payments
            .iter()
            .find(|(q, _)| text(q, "identifier").as_deref() == Some(of.as_str()))
        {
            refunded.insert(r.id.as_str());
            refunded.insert(q.id.as_str());
        }
    }
    (payments, refunded)
}

/// A source's record it took back.
fn record_gone(r: &Record) -> bool {
    matches!(
        r.status.as_deref(),
        Some("cancelled") | Some("entered-in-error")
    )
}

fn of_card(id: &str, c: &crate::cards::Charge, u: i128) -> Value {
    json!({"from": "card", "card": id, "on": c.date,
           "amount": money(u), "currency": c.amount.currency})
}

fn of_payment(r: &Record, u: i128, currency: &str) -> Value {
    json!({"from": "payment", "record": r.id, "on": r.date,
           "amount": money(u), "currency": currency})
}

/// The payments that may be one of a plan's, whose bill's row is `key`
/// (`paper`, unless it is a source's): the source's payments of its
/// organization that name no other bill or visit, its receipts but those
/// another bill's amount claims, the card charges, then what the household
/// marked on it.
fn evidence(
    plan: &Plan,
    key: &str,
    paper: Option<&Document>,
    records: &[Record],
    receipts: &[(&Document, (i128, String), Option<&str>)],
    cards: &[(String, &crate::cards::Charge)],
    marked: &[(&Payment, i128, String)],
) -> Vec<crate::plans::Evidence> {
    let of_record = || {
        let r = records.iter().find(|r| r.id == key)?;
        r.fields.get("provider")?.as_str()
    };
    let org = match paper {
        Some(d) => d.organization.as_deref(),
        None => of_record(),
    }
    .unwrap_or("");
    let mut out = Vec::new();
    let mut add = |id: &str, on: Option<&str>, paid: (i128, String), row: Value, pending: bool| {
        if let Some(on) = on.and_then(day) {
            out.push(crate::plans::Evidence {
                id: id.into(),
                on,
                paid,
                row,
                pending,
            });
        }
    };
    let (payments, refunded) = source_payments(records);
    for (r, paid) in payments {
        let provider = r.fields.get("provider").and_then(Value::as_str);
        let details = r.fields.get("detail").and_then(Value::as_array);
        let elsewhere = details
            .into_iter()
            .flatten()
            .any(|d| s(d, "visit").is_some() || s(d, "bill").is_some_and(|b| b != key));
        let of_org = !org.is_empty() && provider.is_some_and(|pr| same_org(org, pr));
        if of_org && !elsewhere && paid.0 > 0 && !refunded.contains(r.id.as_str()) {
            let row = of_payment(r, paid.0, &paid.1);
            add(&r.id, r.date.as_deref(), paid, row, false);
        }
    }
    for (d, paid, exact) in receipts {
        let biller = match paper {
            Some(b) => same_biller(b, d),
            None => !org.is_empty() && d.organization.as_deref().is_some_and(|o| same_org(org, o)),
        };
        if biller && exact.is_none_or(|b| b == key) {
            let on = paid_on(d);
            let row = json!({"from": "receipt", "document": d.id, "on": on,
                             "amount": money(paid.0), "currency": paid.1});
            add(&d.id, on.as_deref(), paid.clone(), row, false);
        }
    }
    for (id, c) in cards {
        if let Some(u) = units(&c.amount.amount).filter(|_| !c.other_person && plan.charged(org, c))
        {
            let paid = (u, c.amount.currency.clone());
            add(id, Some(&c.date), paid, of_card(id, c, u), c.pending);
        }
    }
    for (pm, u, c) in marked {
        add(
            &pm.id,
            Some(&pm.on),
            (*u, c.clone()),
            of_household(pm, *u, c),
            false,
        );
    }
    out
}

/// The day a receipt says it was paid, else its own.
fn paid_on(d: &Document) -> Option<String> {
    d.statement
        .as_ref()
        .and_then(|s| s.paid_on.clone())
        .or_else(|| d.date.clone())
}

/// What a receipt says was paid.
fn receipt_paid(d: &Document) -> Option<(i128, String)> {
    let of = d.doc_type.as_deref() == Some("receipt");
    d.statement
        .as_ref()
        .filter(|_| of)
        .and_then(|s| s.amount_paid.as_ref())
        .and_then(amount_units)
}

/// The pairs of [`ties`] with what is entered in error as well, of the events
/// as they are with it.
pub fn whole_ties(
    p: &Person,
    idx: &PersonIndex,
    texts: &PersonText,
    events: &Value,
) -> Vec<(String, String)> {
    ties(&table(p, idx, idx, texts, events, Household::default()))
}

/// The bills of the papers in `now`, of those the person has (`all`).
fn table(
    p: &Person,
    now: &PersonIndex,
    all: &PersonIndex,
    texts: &PersonText,
    events: &Value,
    household: Household,
) -> Value {
    let Household {
        payments,
        cards,
        plans,
    } = household;
    let docs = &now.documents;
    let evs: Vec<&Value> = events
        .get("events")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    // A statement a source's bill names (`documents` of a `bill` record) is
    // that bill's paper, not a bill of its own.
    let paper_of: BTreeMap<&str, &str> = all
        .records
        .iter()
        .filter(|r| r.kind == "bill")
        .flat_map(|r| r.documents.iter().map(move |d| (d.as_str(), r.id.as_str())))
        .collect();
    let mut bills = bills_of(docs);
    bills.retain(|b| !paper_of.contains_key(b.doc.id.as_str()));
    bills.sort_by(|a, b| b.date.cmp(&a.date).then(a.doc.id.cmp(&b.doc.id)));
    let first_of: BTreeMap<&str, &str> = bills
        .iter()
        .flat_map(|b| b.papers().map(|id| (id, b.doc.id.as_str())))
        .collect();

    // A payment is of the statement, whichever of its papers it is marked on;
    // one is entered in error when every paper of it is.
    let mut statements = bills_of(&all.documents);
    statements.retain(|b| !paper_of.contains_key(b.doc.id.as_str()));
    let statement_of: BTreeMap<&str, usize> = statements
        .iter()
        .enumerate()
        .flat_map(|(i, b)| b.papers().map(move |id| (id, i)))
        .collect();
    let mut bill_of: BTreeMap<usize, &str> = BTreeMap::new();
    for b in &bills {
        if let Some(i) = statement_of.get(b.doc.id.as_str()) {
            bill_of.entry(*i).or_insert(b.doc.id.as_str());
        }
    }
    let lost: Vec<&Bill> = statements
        .iter()
        .enumerate()
        .filter(|(i, _)| !bill_of.contains_key(i))
        .map(|(_, b)| b)
        .collect();
    let here: BTreeSet<&str> = docs
        .iter()
        .map(|d| d.id.as_str())
        .chain(now.records.iter().map(|r| r.id.as_str()))
        .collect();

    // The payments the household marked on a statement.
    let marked = |of: Option<&usize>| -> Vec<(&Payment, i128, String)> {
        payments
            .iter()
            .filter(|pm| of.is_some() && statement_of.get(pm.document.as_str()) == of)
            .filter_map(|pm| amount_units(&pm.amount).map(|(u, c)| (pm, u, c)))
            .collect()
    };
    let cards: Vec<(String, &crate::cards::Charge)> =
        cards.iter().map(|c| (c.id(&p.id), c)).collect();

    // The plans, by the bill each is on, and what each payment of one paid.
    // One on a bill that is gone is on none.
    let mut on_plan: BTreeMap<String, crate::plans::Matched> = BTreeMap::new();
    let mut planned: BTreeMap<String, Planned> = BTreeMap::new();
    // The other bills a plan says it pays, by id, with the bill it is on.
    let mut also_on: BTreeMap<String, String> = BTreeMap::new();
    if !plans.is_empty() {
        let standing: Vec<&Bill> = bills.iter().collect();
        let paid_by: Vec<(&Document, (i128, String), Option<&str>)> = docs
            .iter()
            .filter_map(|d| {
                let paid = receipt_paid(d)?;
                let on = paid_on(d).as_deref().and_then(day);
                let exact = pays(&standing, d, &paid, on).filter(|(_, exact)| *exact);
                Some((d, paid, exact.map(|(id, _)| id)))
            })
            .collect();
        for plan in plans {
            let of = statement_of.get(plan.document.as_str());
            let source = paper_of.get(plan.document.as_str()).copied();
            let source = source.unwrap_or(plan.document.as_str());
            let is_source = |r: &&Record| r.kind == "bill" && r.id == source && !record_gone(r);
            let (key, paper) = match of.and_then(|i| bill_of.get(i)) {
                Some(id) => (*id, docs.iter().find(|d| d.id == **id)),
                None if now.records.iter().any(|r| is_source(&r)) => (source, None),
                None => continue,
            };
            if on_plan.contains_key(key) {
                continue;
            }
            let others = plan.also.iter().map(|d| statement_of.get(d.as_str()));
            let mut paid_here = marked(of);
            for other in others.filter(|o| o.is_some() && *o != of) {
                paid_here.extend(marked(other));
                if let Some(id) = other.and_then(|i| bill_of.get(i)) {
                    also_on.insert(id.to_string(), key.to_string());
                }
            }
            let mut found = evidence(plan, key, paper, &now.records, &paid_by, &cards, &paid_here);
            // What one plan took is no other's.
            found.retain(|e| !planned.contains_key(&e.id));
            let m = crate::plans::matched(plan, found);
            for (e, counted) in m.found() {
                let of = Planned {
                    plan: plan.id.clone(),
                    bill: key.to_string(),
                    counted,
                    pending: e.pending,
                };
                planned.insert(e.id.clone(), of);
            }
            on_plan.insert(key.to_string(), m);
        }
    }

    // Receipts: to the bill they pay, else to the visit they were paid at.
    let mut receipts: Vec<Receipt> = Vec::new();
    for d in docs {
        let Some(paid) = receipt_paid(d) else {
            continue;
        };
        let on = paid_on(d);
        let on_day = on.as_deref().and_then(day);
        // One entered in error takes from no bill that stands what is its to
        // the cent, and what may be its pays no other.
        let standing: Vec<&Bill> = bills.iter().collect();
        let exact = pays(&standing, d, &paid, on_day).filter(|(_, exact)| *exact);
        let of = exact.or_else(|| pays(&[&standing[..], &lost[..]].concat(), d, &paid, on_day));
        let on_a_plan = planned.get(d.id.as_str()).map(|x| x.bill.as_str());
        let here = |b: &&Bill| Some(b.doc.id.as_str()) == on_a_plan;
        let on_a_plan = on_a_plan.map(|key| (key, bills.iter().find(here)));
        let (bill, lost) = match of {
            // One of a plan's payments pays the plan's bill.
            _ if on_a_plan.is_some() => {
                let paper = on_a_plan.and_then(|(_, b)| b);
                (paper.map(|b| b.doc.id.as_str()), None)
            }
            Some((id, _)) if lost.iter().any(|b| b.doc.id == id) => (None, Some(id)),
            of => (of.map(|(id, _)| id), None),
        };
        let event = if bill.is_some() || lost.is_some() || on_a_plan.is_some() {
            None
        } else {
            let org = d.organization.as_deref().unwrap_or("");
            on_day.and_then(|od| {
                let hits: Vec<usize> = evs
                    .iter()
                    .enumerate()
                    .filter(|(_, ev)| {
                        let (Some(st), Some(en)) =
                            (s(ev, "start").and_then(day), s(ev, "end").and_then(day))
                        else {
                            return false;
                        };
                        st <= od
                            && od <= en
                            && !org.is_empty()
                            && (s(ev, "place").is_some_and(|pl| same_org(org, pl))
                                || claims_of(ev)
                                    .filter_map(|m| s(m, "provider"))
                                    .any(|pr| same_org(org, pr)))
                    })
                    .map(|(i, _)| i)
                    .collect();
                match hits.as_slice() {
                    [i] => Some(*i),
                    _ => None,
                }
            })
        };
        receipts.push(Receipt {
            doc: d,
            on,
            paid,
            bill,
            lost,
            event,
        });
    }

    let mut out_bills = Map::new();
    // Each bill as it was put, and its row with its claim's share and whether
    // no insurer is billed for it: told apart from one another once all are.
    let mut placed: Vec<Placed> = Vec::new();
    let mut rows: Vec<(Map<String, Value>, Option<i128>, bool)> = Vec::new();
    let mut calls = Vec::new();
    // The claims a bill or a payment has met: no longer "not billed yet".
    let mut met: BTreeSet<String> = BTreeSet::new();
    // What payments of less than a share paid toward it.
    let mut partial: Vec<Partial> = Vec::new();
    for b in &bills {
        let d = b.doc;
        let org = d.organization.as_deref().unwrap_or("");
        let currency = b
            .due
            .as_ref()
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| "USD".into());
        let mut paid: Vec<Value> = Vec::new();
        let mut paid_u: i128 = 0;
        // A payment in another currency is listed, not counted, and so is one
        // a plan has already by another that tells of it.
        let mut count = |u: i128, c: &str, mut row: Value| {
            let id = ["document", "id", "record", "card"];
            let id = id.iter().find_map(|k| s(&row, k)).unwrap_or("");
            let told = planned.get(id).is_some_and(|x| !x.counted);
            if c == currency && !told {
                paid_u = paid_u.saturating_add(u);
            } else {
                row["counted"] = json!(false);
            }
            paid.push(row);
        };
        for r in receipts.iter().filter(|r| r.bill == Some(d.id.as_str())) {
            count(r.paid.0, &r.paid.1, of_receipt(r));
        }
        let of = statement_of.get(d.id.as_str());
        for (pm, u, c) in marked(of) {
            count(u, &c, of_household(pm, u, &c));
        }
        // A plan's card charges and source's payments, which pay a paper bill
        // by the plan alone.
        let plan = on_plan.get(&d.id);
        for (e, _) in plan.into_iter().flat_map(|m| m.found()) {
            if !e.pending && matches!(s(&e.row, "from"), Some("card" | "payment")) {
                count(e.paid.0, &e.paid.1, e.row.clone());
            }
        }
        in_order(&mut paid);
        let held = evs
            .iter()
            .enumerate()
            .find_map(|(i, ev)| holds(ev, &d.id).map(|m| (i, m)));
        // What was paid, when anything was: a claim whose share it equals is
        // the bill's.
        let paid_share = Some(paid_u).filter(|u| *u > 0);
        let equal_share = |ev: &Value, c: &Value| {
            paid_share.is_some_and(|u| owed(c) == Some(u) && currency_of(ev) == currency)
        };
        let (event, rule, claim) = match &held {
            Some((i, m)) => {
                let ev = evs[*i];
                let claims: Vec<&Value> = claims_of(ev).collect();
                let by_org: Vec<&&Value> = claims
                    .iter()
                    .filter(|c| {
                        s(c, "provider").is_some_and(|pr| !org.is_empty() && same_org(org, pr))
                    })
                    .collect();
                let paid_equal: Vec<&&Value> =
                    claims.iter().filter(|c| equal_share(ev, c)).collect();
                // The claim D3s matched by amount; else the one whose share
                // the payments equal; else the one from the bill's
                // organization; else the event's only claim.
                let claim = s(m, "matches")
                    .and_then(|r| claims.iter().find(|c| s(c, "record") == Some(r)).copied())
                    .or(match paid_equal.as_slice() {
                        [c] => Some(**c),
                        _ => None,
                    })
                    .or(match (by_org.as_slice(), claims.as_slice()) {
                        ([c], _) => Some(**c),
                        ([], [c]) => Some(*c),
                        _ => None,
                    });
                (Some(*i), s(m, "rule").map(str::to_string), claim)
            }
            None => (None, None, None),
        };
        if let Some(c) = claim {
            if let Some(r) = s(c, "record") {
                met.insert(r.to_string());
            }
        }
        // D3 joined the bill to the only visit of its day, by its date alone
        // (`likely`; `sure` when its amount due is the visit's whole share).
        // When what was paid equals no claim of that visit but the share of
        // exactly one claim of another event in the 6 months before the bill,
        // the two disagree: the bill says so, and keeps its event.
        let date_only = held
            .as_ref()
            .is_some_and(|(_, m)| s(m, "confidence") != Some("sure"));
        let conflict = match (
            &held,
            rule.as_deref(),
            paid_share,
            b.date.as_deref().and_then(day),
        ) {
            (Some((i, _)), Some("D3"), Some(paid), Some(bd))
                if date_only
                    && !claims_of(evs[*i]).any(|c| equal_share(evs[*i], c))
                    && !(currency_of(evs[*i]) == currency
                        && s(evs[*i].pointer("/money").unwrap_or(&Value::Null), "you_owe")
                            .and_then(units)
                            == Some(paid)) =>
            {
                let others: Vec<(usize, &Value)> = evs
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| j != i)
                    .filter(|(_, ev)| {
                        s(ev, "end")
                            .or(s(ev, "start"))
                            .and_then(day)
                            .is_some_and(|e| bd - 183 <= e && e <= bd)
                    })
                    .flat_map(|(j, ev)| claims_of(ev).map(move |c| (j, c)))
                    .filter(|(j, c)| equal_share(evs[*j], c))
                    .collect();
                match others.as_slice() {
                    [(j, c)] => Some(json!({
                        "reason": "paid_equals_another_claim",
                        "claim": s(c, "record"),
                        "event": s(evs[*j], "id"),
                    })),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(i) = event {
            // A bill from a provider meets that provider's claims in its event.
            for c in claims_of(evs[i]) {
                if s(c, "provider").is_some_and(|pr| !org.is_empty() && same_org(org, pr)) {
                    if let Some(r) = s(c, "record") {
                        met.insert(r.to_string());
                    }
                }
            }
        }
        let mut row = Map::new();
        if !b.copies.is_empty() {
            row.insert("copies".into(), json!(b.copies));
        }
        let st = d.statement.as_ref();
        row.insert("organization".into(), json!(d.organization));
        row.insert("title".into(), json!(d.title));
        row.insert("date".into(), json!(b.date));
        row.insert("currency".into(), json!(currency));
        if let Some((u, _)) = &b.due {
            row.insert("amount_due".into(), json!(money(*u)));
            if let Some(from) = st.and_then(|s| s.amount_due_from.as_deref()) {
                row.insert("amount_due_from".into(), json!(from));
            }
        }
        if let Some(v) = st.and_then(|s| s.due_date.clone()) {
            row.insert("due_date".into(), json!(v));
        }
        if let Some(v) = st.and_then(|s| s.phone.clone()) {
            row.insert("phone".into(), json!(v));
        }
        if let Some(i) = event {
            row.insert("event".into(), json!(s(evs[i], "id")));
        }
        if let Some(r) = &rule {
            row.insert("rule".into(), json!(r));
        }
        if let Some(c) = claim {
            row.insert("claim".into(), json!(s(c, "record")));
            if let Some(v) = s(c, "you_owe") {
                row.insert("claim_you_owe".into(), json!(v));
            }
        }
        if let Some(c) = &conflict {
            row.insert("conflict".into(), c.clone());
        }
        row.insert("paid".into(), json!(paid));
        row.insert("paid_total".into(), json!(money(paid_u)));
        // A plan paid in full settles its bill, whatever the bill asked.
        let done = plan.is_some_and(|m| m.completed().is_some());
        let left = b.due.as_ref().map(|(due, _)| due.saturating_sub(paid_u));
        let left = if done { Some(0) } else { left };
        let settled = left.is_some_and(|l| l <= 0);
        if let Some(left) = left {
            row.insert("left".into(), json!(money(left.max(0))));
        }
        row.insert("settled".into(), json!(settled));
        if let Some(m) = plan {
            row.insert("plan".into(), m.json());
        }
        let gone: Vec<&str> = of
            .into_iter()
            .flat_map(|i| statements[*i].papers())
            .filter(|id| !here.contains(id))
            .collect();
        if !gone.is_empty() {
            row.insert("in_error".into(), json!(gone));
        }
        if standing::document_differs(d) {
            row.insert("differs".into(), json!(true));
        }
        // What an insurer was billed for is not one no insurer is.
        let self_pay = texts
            .texts
            .get(&d.id)
            .filter(|_| claim.is_none())
            .and_then(|t| crate::bill::self_pay(d, t));
        if let Some(kind) = self_pay {
            row.insert("self_pay".into(), json!(kind));
        }
        placed.push(Placed {
            doc: d,
            date: b.date.clone(),
            due: b.due.clone(),
            event,
            by_date: date_only,
            claim: claim.and_then(|c| s(c, "record")).map(str::to_string),
        });
        rows.push((row, claim.and_then(owed), self_pay.is_some()));
    }

    for (i, (mut row, claim_owed, self_pay)) in rows.into_iter().enumerate() {
        let b = &placed[i];
        let id = b.doc.id.as_str();
        // Newest first, so the first later one is the newest.
        let later = |o: &&Placed| o.doc.id != id && o.date > b.date && replaces(o, b);
        if let Some(o) = placed.iter().find(later) {
            row.insert("superseded_by".into(), json!(o.doc.id));
        }
        // A later statement of a bill on a plan, of the same account by its
        // number, asks for what the plan pays: no more than the plan is.
        let account = |d: &Document| d.statement.as_ref().and_then(|s| s.account.clone());
        let named = also_on
            .get_key_value(id)
            .filter(|_| !on_plan.contains_key(id))
            .and_then(|(_, of)| Some((of, on_plan.get(of)?)));
        let on = placed.iter().find_map(|o| {
            let plan = on_plan
                .get(&o.doc.id)
                .filter(|_| !on_plan.contains_key(id))?;
            let same = crate::bill::same_account(&account(o.doc)?, &account(b.doc)?);
            let (due, currency) = b.due.as_ref()?;
            let within = *due <= plan.total() && *currency == plan.plan.amount.currency;
            (same && within && o.date < b.date).then_some((&o.doc.id, plan))
        });
        let on = named.or(on);
        if let Some((of, plan)) = on {
            row.insert("plan_on".into(), json!(of));
            // Asked before the plan was paid in full: paid by it.
            let asked = b.date.as_deref().and_then(day);
            if plan
                .completed()
                .is_some_and(|end| named.is_some() || asked.is_some_and(|on| on <= end))
            {
                row.insert("left".into(), json!(money(0)));
                row.insert("settled".into(), json!(true));
            }
        }
        let settled = row.get("settled") == Some(&json!(true));
        let currency = row.get("currency").cloned().unwrap_or(Value::Null);

        // Worth a call: what the bill asks against what the claim says, or
        // a payment its plan missed. One on a plan is agreed on, so it is
        // not for what it asks.
        let due = b.due.as_ref().map(|(u, _)| *u);
        let ev_id = b.event.and_then(|i| s(evs[i], "id"));
        // A later statement from a biller repeats an earlier one's balance:
        // its claim is that bill's, not missing.
        let earlier = |o: &Placed| o.doc.id != id && o.date < b.date && replaces(b, o);
        let follows = placed.iter().any(earlier);
        // What the several claims of its visit say is owed: those from its
        // organization, else all when none of them has a share.
        let org = b.doc.organization.as_deref().unwrap_or("");
        let in_all = |i: usize| -> Option<i128> {
            let claims: Vec<&Value> = claims_of(evs[i]).collect();
            let of_org = |c: &&Value| {
                s(c, "provider").is_some_and(|pr| !org.is_empty() && same_org(org, pr))
            };
            let from_org: Vec<&Value> = claims.iter().copied().filter(of_org).collect();
            let these = if from_org.is_empty() {
                &claims
            } else {
                &from_org
            };
            let sum = these
                .iter()
                .try_fold(0i128, |t, c| t.checked_add(owed(c)?))?;
            let told = !these.is_empty() && (!from_org.is_empty() || sum == 0);
            let same = currency == currency_of(evs[i]);
            (told && same && !self_pay).then_some(sum)
        };
        let owed_in_all = match claim_owed {
            None if b.claim.is_none() => b.event.and_then(in_all),
            _ => None,
        };
        let reason = match (due, claim_owed, b.event) {
            _ if on.is_some() || on_plan.contains_key(id) => None,
            (Some(due), Some(o), _) if due > o => Some("asks_more"),
            (Some(due), Some(o), _) if 0 < due && due < o => Some("asks_less"),
            // Of several claims none is told as its own: above them all.
            (Some(due), None, _) if owed_in_all.is_some_and(|o| due > o) => Some("asks_more"),
            (Some(due), None, ev)
                if due > 0
                    && !follows
                    && !self_pay
                    && ev.is_none_or(|i| claims_of(evs[i]).next().is_none()) =>
            {
                Some("no_claim")
            }
            _ => None,
        };
        // A settled bill asks for nothing more.
        if let Some(reason) = reason.filter(|_| !settled) {
            calls.push(json!({
                "reason": reason,
                "bill": id,
                "claim": b.claim,
                "event": ev_id,
                "asked": due.map(money),
                "owed": claim_owed.or(owed_in_all).map(money),
                "currency": currency,
            }));
        }
        if let Some(plan) = on_plan.get(id).filter(|_| !settled) {
            calls.extend(missed_call(plan, id, b.claim.as_deref(), ev_id));
        }
        out_bills.insert(id.to_string(), Value::Object(row));
    }

    // A source's own bills and payments (`bill` and `payment` records).
    let from_records = from_records(
        &now.records,
        &evs,
        &cards,
        (&on_plan, &planned),
        &mut met,
        &mut partial,
        &mut calls,
    );
    if !from_records.bills.is_empty() {
        // Newest first by date, then by id, as the paper bills are.
        let mut all_bills: Vec<(String, Value)> = std::mem::take(&mut out_bills)
            .into_iter()
            .chain(from_records.bills)
            .collect();
        all_bills.sort_by(|(a, x), (b, y)| s(y, "date").cmp(&s(x, "date")).then(a.cmp(b)));
        out_bills = all_bills.into_iter().collect();
    }

    // Desk payments: paid at a visit, and more than its claims say is owed.
    let mut out_receipts = Vec::new();
    for r in &receipts {
        let mut row = json!({
            "document": r.doc.id,
            "organization": r.doc.organization,
            "on": r.on,
            "amount": money(r.paid.0),
            "currency": r.paid.1,
        });
        if let Some(b) = r.bill {
            row["bill"] = json!(b);
        }
        if let Some(b) = r.lost {
            row["bill_in_error"] = json!(b);
        }
        if let Some(i) = r.event {
            let ev = evs[i];
            row["event"] = json!(s(ev, "id"));
            let org = r.doc.organization.as_deref().unwrap_or("");
            let from_org: Vec<&Value> = claims_of(ev)
                .filter(|c| s(c, "provider").is_some_and(|pr| same_org(org, pr)))
                .collect();
            let these: Vec<&Value> = if from_org.is_empty() {
                claims_of(ev).collect()
            } else {
                from_org
            };
            let owed_sum: Option<i128> = these
                .iter()
                .try_fold(0i128, |sum, c| sum.checked_add(owed(c)?));
            // What was paid meets the claims when it is at least their
            // share; less leaves the rest owed.
            let ids: Vec<String> = these
                .iter()
                .filter_map(|c| s(c, "record").map(str::to_string))
                .collect();
            match owed_sum {
                Some(o) if r.paid.1 == currency_of(ev) && r.paid.0 < o => {
                    partial.push(Partial {
                        claims: ids,
                        paid: r.paid.0,
                        from: json!({"from": "receipt", "document": r.doc.id}),
                    });
                }
                _ => met.extend(ids),
            }
            if let (Some(o), false) = (owed_sum, these.is_empty()) {
                if r.paid.1 == currency_of(ev) && r.paid.0 > o {
                    calls.push(json!({
                        "reason": "desk_copay",
                        "bill": r.doc.id,
                        "claim": match these.as_slice() { [c] => s(c, "record"), _ => None },
                        "event": s(ev, "id"),
                        "asked": money(r.paid.0),
                        "owed": money(o),
                        "currency": r.paid.1,
                    }));
                }
            }
        }
        out_receipts.push(row);
    }
    out_receipts.sort_by(|a, b| {
        s(b, "on")
            .cmp(&s(a, "on"))
            .then(s(a, "document").cmp(&s(b, "document")))
    });

    // Not billed yet: each event's shares, by provider, nothing has met.
    let mut not_billed = Vec::new();
    // What each payment of less than a share has still to be counted toward.
    let mut toward_left: Vec<i128> = partial.iter().map(|pt| pt.paid).collect();
    for ev in &evs {
        let mut by_provider: BTreeMap<String, (Vec<String>, i128)> = BTreeMap::new();
        for c in claims_of(ev) {
            let (Some(id), Some(o)) = (s(c, "record"), owed(c)) else {
                continue;
            };
            if o <= 0 || met.contains(id) {
                continue;
            }
            let e = by_provider
                .entry(s(c, "provider").unwrap_or("").to_string())
                .or_default();
            e.0.push(id.to_string());
            e.1 = e.1.saturating_add(o);
        }
        for (provider, (claims, sum)) in by_provider {
            // A payment of less than these claims' share paid toward them:
            // only the rest is still owed, and from where it was paid.
            // Counted where it shares a claim with the row, up to what is
            // left of the row and of the payment, so none is counted twice.
            let mut paid: i128 = 0;
            let mut toward: Vec<&Partial> = Vec::new();
            for (pt, left) in partial.iter().zip(toward_left.iter_mut()) {
                if *left <= 0 || !pt.claims.iter().any(|c| claims.contains(c)) {
                    continue;
                }
                let take = (*left).min(sum - paid);
                if take <= 0 {
                    continue;
                }
                *left -= take;
                paid += take;
                toward.push(pt);
            }
            let sum = sum - paid;
            if sum <= 0 {
                continue;
            }
            let fill = s(ev, "kind") == Some("fill")
                || claims_of(ev).any(|c| {
                    claims.iter().any(|x| s(c, "record") == Some(x)) && s(c, "role") == Some("fill")
                });
            let mut row = json!({
                "event": s(ev, "id"),
                "start": s(ev, "start"),
                "provider": if provider.is_empty() { Value::Null } else { json!(provider) },
                "claims": claims,
                "you_owe": money(sum),
                "currency": currency_of(ev),
            });
            if fill {
                row["fill"] = json!(true);
            }
            if paid > 0 {
                row["paid_total"] = json!(money(paid));
                row["paid_from"] =
                    json!(toward.iter().map(|pt| pt.from.clone()).collect::<Vec<_>>());
            }
            not_billed.push(row);
        }
    }

    // What is entered in error, and the payments that stay on a bill that is.
    let mut in_error: BTreeMap<&str, Gone> = BTreeMap::new();
    let gone_records = all.records.iter().filter(|r| !here.contains(r.id.as_str()));
    for r in gone_records.filter(|r| r.kind == "claim") {
        in_error.insert(&r.id, Gone::Claim);
    }
    for d in all
        .documents
        .iter()
        .filter(|d| !here.contains(d.id.as_str()))
    {
        let of = statement_of.get(d.id.as_str());
        let first = of.map(|i| statements[*i].doc.id.as_str());
        let stands = of.and_then(|i| bill_of.get(i).copied());
        let gone = match (d.doc_type.as_deref(), stands.or(first)) {
            (Some("receipt"), _) => Gone::Receipt,
            (_, Some(bill)) if bill != d.id => Gone::Copy { bill },
            (_, Some(_)) => {
                let receipts = receipts.iter().filter(|r| r.lost == first);
                let mut not_applied: Vec<Value> = receipts.map(of_receipt).collect();
                let marked = marked(of);
                not_applied.extend(marked.iter().map(|(pm, u, c)| of_household(pm, *u, c)));
                in_order(&mut not_applied);
                Gone::Bill { not_applied }
            }
            (_, None) => continue,
        };
        in_error.insert(&d.id, gone);
    }

    // A payment the household marked on a paper before it was a source's
    // bill's statement: the source gives its payments, so it is not applied.
    let mut marked_on_source: Vec<Value> = payments
        .iter()
        .filter_map(|pm| {
            let bill = paper_of.get(pm.document.as_str())?;
            let (u, c) = amount_units(&pm.amount)?;
            let mut row = of_household(pm, u, &c);
            row["document"] = json!(pm.document);
            row["bill"] = json!(bill);
            Some(row)
        })
        .collect();
    in_order(&mut marked_on_source);

    let mut out = json!({
        "schema": SCHEMA,
        "person": p.id,
        "bills": out_bills,
        "copy_of": first_of
            .iter()
            .filter(|(copy, first)| copy != first)
            .map(|(copy, first)| (copy.to_string(), json!(first)))
            .collect::<Map<String, Value>>(),
        "receipts": out_receipts,
        "payments": from_records.payments,
        "cards": from_records.cards,
        "self_paid": from_records.self_paid,
        "marked_on_source": marked_on_source,
        "worth_a_call": calls,
        "not_billed": not_billed,
    });
    if !in_error.is_empty() {
        out["in_error"] = json!(in_error);
    }
    out
}

/// An amount field of a record (`{amount, currency}`), in units.
fn amount_field(v: Option<&Value>) -> Option<(i128, String)> {
    let a = v?;
    let u = units(a.get("amount")?.as_str()?)?;
    let c = a.get("currency").and_then(Value::as_str).unwrap_or("USD");
    Some((u, c.to_string()))
}

/// The events that hold a day and are of an organization: by their place,
/// or by a claim's provider.
fn events_of(evs: &[&Value], org: &str, on: Option<i64>) -> Vec<usize> {
    let Some(od) = on else {
        return Vec::new();
    };
    evs.iter()
        .enumerate()
        .filter(|(_, ev)| {
            let (Some(st), Some(en)) = (s(ev, "start").and_then(day), s(ev, "end").and_then(day))
            else {
                return false;
            };
            st <= od
                && od <= en
                && !org.is_empty()
                && (s(ev, "place").is_some_and(|pl| same_org(org, pl))
                    || claims_of(ev)
                        .filter_map(|m| s(m, "provider"))
                        .any(|pr| same_org(org, pr)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// A source's bill, as the bills table reads it.
struct SourceBill<'a> {
    rec: &'a Record,
    org: &'a str,
    owed: Option<(i128, String)>,
    patient_paid: Option<(i128, String)>,
    /// The patient's share it gives, before any payment.
    patient_responsibility: Option<(i128, String)>,
    start: Option<i64>,
    cancelled: bool,
    settled: bool,
}

/// What a source's own bills and payments add to the bills table.
struct FromRecords {
    bills: Vec<(String, Value)>,
    payments: Vec<Value>,
    self_paid: Vec<Value>,
    /// The card charges (0.9.20 and later), apart from `payments`, whose
    /// rows are records.
    cards: Vec<Value>,
}

/// The visit a card charge pays: its event, the claims, and what it equals.
type Chosen<'a> = Option<(usize, Vec<(usize, &'a Value)>, &'static str)>;

/// What `paid` of claims `ids` (their members, of one event) does: meets
/// them when it is at least their share, and is worth a call (`reason`) when
/// it is more; is paid toward them when it is less.
#[allow(clippy::too_many_arguments)]
fn meet(
    evs: &[&Value],
    members: &[(usize, &Value)],
    paid: &(i128, String),
    from: Value,
    reason: &str,
    payment: &str,
    met: &mut BTreeSet<String>,
    partial: &mut Vec<Partial>,
    calls: &mut Vec<Value>,
) {
    let Some((i, _)) = members.first() else {
        return;
    };
    let ev = evs[*i];
    let ids: Vec<String> = members
        .iter()
        .filter_map(|(_, c)| s(c, "record").map(str::to_string))
        .collect();
    let owed_sum = members
        .iter()
        .try_fold(0i128, |sum, (_, c)| sum.checked_add(owed(c)?));
    let same = paid.1 == currency_of(ev);
    match owed_sum {
        Some(o) if same && paid.0 < o => partial.push(Partial {
            claims: ids,
            paid: paid.0,
            from,
        }),
        Some(o) if same && paid.0 > o => {
            calls.push(json!({
                "reason": reason,
                "payment": payment,
                "claim": match ids.as_slice() { [c] => Some(c.clone()), _ => None },
                "event": s(ev, "id"),
                "asked": money(paid.0),
                "owed": money(o),
                "currency": paid.1,
            }));
            met.extend(ids);
        }
        _ => met.extend(ids),
    }
}

/// The bills and payments a source gives itself (`bill` and `payment`
/// records, docs/data-contract.md "Bills and payments from a source"):
/// - a payment's detail meets the claims of the visit it names, by its
///   amount, or pays the bill it names;
/// - a payment that names neither pays the one bill of its organization
///   whose amount it equals, never split, else is a desk payment of the
///   only visit there that day;
/// - one for a period with no amount of a visit is self-paid, and meets no
///   claim; a claim of that period that shows a share is worth a call;
/// - less than a share leaves the rest owed; a refund and what it refunds
///   pay nothing.
fn from_records(
    records: &[Record],
    evs: &[&Value],
    cards: &[(String, &crate::cards::Charge)],
    (on_plan, planned): (
        &BTreeMap<String, crate::plans::Matched>,
        &BTreeMap<String, Planned>,
    ),
    met: &mut BTreeSet<String>,
    partial: &mut Vec<Partial>,
    calls: &mut Vec<Value>,
) -> FromRecords {
    let field = |r: &'_ Record, k: &str| -> Option<String> {
        r.fields.get(k).and_then(Value::as_str).map(str::to_string)
    };
    let members: BTreeMap<&str, (usize, &Value)> = evs
        .iter()
        .enumerate()
        .flat_map(|(i, ev)| claims_of(ev).filter_map(move |m| Some((s(m, "record")?, (i, m)))))
        .collect();
    let mut of_visit: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for r in records.iter().filter(|r| r.kind == "claim") {
        if let Some(v) = field(r, "visit") {
            of_visit.entry(v).or_default().push(r.id.as_str());
        }
    }
    let source_bills: Vec<SourceBill> = records
        .iter()
        .filter(|r| r.kind == "bill")
        .map(|r| {
            let owed = amount_field(r.fields.get("owed"));
            let start = r
                .fields
                .get("service_period")
                .and_then(|p| s(p, "start"))
                .or(r.date.as_deref())
                .and_then(day);
            SourceBill {
                rec: r,
                org: r
                    .fields
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                patient_paid: amount_field(r.fields.get("patient_paid")),
                patient_responsibility: amount_field(r.fields.get("patient_responsibility")),
                start,
                cancelled: record_gone(r),
                settled: r.status.as_deref() == Some("balanced")
                    || owed.as_ref().is_some_and(|(u, _)| *u <= 0),
                owed,
            }
        })
        .collect();

    let (payments, refunded) = source_payments(records);

    let mut on_bill: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    // Of those, what was put on a bill because it equals what the bill owes
    // or says was paid: its source may not have netted it yet.
    let mut by_equal: BTreeMap<&str, i128> = BTreeMap::new();
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    // What receipts met before: a card charge can still pay it.
    let met_before = met.clone();
    let mut out_payments = Vec::new();
    let mut out_cards = Vec::new();
    let mut self_paid = Vec::new();
    for (r, paid) in &payments {
        let id = r.id.as_str();
        let org = r
            .fields
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut row = json!({
            "record": id,
            "provider": field(r, "provider"),
            "on": r.date,
            "amount": money(paid.0),
            "currency": paid.1,
        });
        let paid_row = |u: i128| of_payment(r, u, &paid.1);
        let from = json!({"from": "payment", "record": id});
        if refunded.contains(id) {
            row["refunded"] = json!(true);
            out_payments.push(row);
            continue;
        }
        // A refund of a charge the stream does not have.
        if paid.0 < 0 {
            row["refund"] = json!(true);
            out_payments.push(row);
            continue;
        }
        let details: Vec<&Value> = r
            .fields
            .get("detail")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        // One of a plan's payments pays the plan's bill, and no other. One
        // whose detail names that bill pays it by the detail, below.
        let named = details.iter().any(|d| s(d, "bill").is_some());
        if let Some(of) = planned.get(id).filter(|_| !named) {
            // A source's bill: its own payments pay it here.
            if let Some(b) = source_bills.iter().find(|b| b.rec.id == of.bill) {
                let on = on_bill.entry(b.rec.id.as_str()).or_default();
                on.push(paid_row(paid.0));
            }
            row["applied"] = json!([of_plan(of, paid.0, "plan")]);
            out_payments.push(row);
            continue;
        }
        let of_detail = |d: &Value| amount_field(d.get("amount"));
        let period = r.fields.get("period");
        let mut applied: Vec<Value> = Vec::new();
        // A charge for a period is self-paid, of no claim, unless the
        // platform ties it to a visit or a bill by an amount.
        let tied = |d: &&Value| {
            (s(d, "visit").is_some() || s(d, "bill").is_some()) && of_detail(d).is_some()
        };
        if period.is_some() && !details.iter().any(tied) {
            self_paid.push(json!({
                "payment": id,
                "provider": field(r, "provider"),
                "period": period,
                "amount": money(paid.0),
                "currency": paid.1,
            }));
            row["self_paid"] = json!(true);
            let at = |k: &str| period.and_then(|p| s(p, k)).and_then(day);
            let (from_day, to_day) = (at("start"), at("end"));
            let visits: BTreeSet<&str> = details.iter().filter_map(|d| s(d, "visit")).collect();
            for ev in evs {
                let inside = match (s(ev, "start").and_then(day), from_day) {
                    (Some(st), Some(a)) => a <= st && to_day.is_none_or(|b| st <= b),
                    _ => false,
                };
                let named = ev
                    .get("members")
                    .and_then(Value::as_array)
                    .is_some_and(|ms| {
                        ms.iter()
                            .any(|m| s(m, "record").is_some_and(|x| visits.contains(x)))
                    });
                for c in claims_of(ev) {
                    let of_org =
                        !org.is_empty() && s(c, "provider").is_some_and(|pr| same_org(org, pr));
                    if !(named || inside && of_org) {
                        continue;
                    }
                    if let Some(o) = owed(c).filter(|o| *o > 0) {
                        calls.push(json!({
                            "reason": "subscription_and_share",
                            "payment": id,
                            "claim": s(c, "record"),
                            "event": s(ev, "id"),
                            "asked": money(paid.0),
                            "owed": money(o),
                            "currency": currency_of(ev),
                        }));
                    }
                }
            }
            out_payments.push(row);
            continue;
        }
        let names_any = details
            .iter()
            .any(|d| s(d, "bill").is_some() || s(d, "visit").is_some());
        if !names_any {
            // The one bill of its organization it equals, never split.
            let equal: Vec<&SourceBill> = source_bills
                .iter()
                .filter(|b| !b.cancelled && !taken.contains(b.rec.id.as_str()))
                .filter(|b| !org.is_empty() && same_org(b.org, org))
                .filter(|b| b.owed.as_ref() == Some(paid) || b.patient_paid.as_ref() == Some(paid))
                .collect();
            if let [b] = equal.as_slice() {
                taken.insert(b.rec.id.as_str());
                on_bill
                    .entry(b.rec.id.as_str())
                    .or_default()
                    .push(paid_row(paid.0));
                let e = by_equal.entry(b.rec.id.as_str()).or_default();
                *e = e.saturating_add(paid.0);
                applied.push(json!({"bill": b.rec.id, "amount": money(paid.0), "by": "equal"}));
            } else if let [i] = events_of(evs, org, r.date.as_deref().and_then(day)).as_slice() {
                // Paid at the only visit there that day.
                let ev = evs[*i];
                let from_org: Vec<(usize, &Value)> = claims_of(ev)
                    .filter(|c| s(c, "provider").is_some_and(|pr| same_org(org, pr)))
                    .map(|c| (*i, c))
                    .collect();
                let these = if from_org.is_empty() {
                    claims_of(ev).map(|c| (*i, c)).collect()
                } else {
                    from_org
                };
                meet(
                    evs,
                    &these,
                    paid,
                    from.clone(),
                    "desk_copay",
                    id,
                    met,
                    partial,
                    calls,
                );
                applied.push(json!({"event": s(ev, "id"), "amount": money(paid.0), "by": "day"}));
            }
        } else {
            // What one detail does not price, a payment of one detail does.
            let single = details.len() == 1;
            for d in &details {
                let amount = of_detail(d).or_else(|| single.then(|| paid.clone()));
                if let Some(b) = s(d, "bill") {
                    if let Some((u, _)) = &amount {
                        on_bill.entry(b).or_default().push(paid_row(*u));
                        applied.push(json!({"bill": b, "amount": money(*u), "by": "detail"}));
                    }
                    continue;
                }
                let Some(v) = s(d, "visit") else { continue };
                let Some(amount) = amount else {
                    applied.push(json!({"visit": v, "by": "detail"}));
                    continue;
                };
                let claims = of_visit.get(v).cloned().unwrap_or_default();
                let these: Vec<(usize, &Value)> = claims
                    .iter()
                    .filter_map(|c| members.get(c).copied())
                    .collect();
                meet(
                    evs,
                    &these,
                    &amount,
                    from.clone(),
                    "paid_more",
                    id,
                    met,
                    partial,
                    calls,
                );
                applied.push(json!({"visit": v, "claims": claims, "amount": money(amount.0), "by": "detail"}));
            }
        }
        if !applied.is_empty() {
            row["applied"] = json!(applied);
        }
        out_payments.push(row);
    }

    // Card charges (0.9.20 and later): after the source's own payments, which
    // come first, so a claim one of them met is paid already.
    let met_by_records: BTreeSet<String> = met.difference(&met_before).cloned().collect();
    let mut card_taken: BTreeSet<String> = BTreeSet::new();
    let mut same_taken: BTreeSet<&str> = BTreeSet::new();
    for (cid, c) in cards {
        let Some(paid) = units(&c.amount.amount).map(|u| (u, c.amount.currency.clone())) else {
            continue;
        };
        let on = day(&c.date);
        let mut row = json!({
            "card": cid,
            "provider": c.merchant,
            "on": c.date,
            "amount": money(paid.0),
            "currency": paid.1,
            "evidence": {
                "source": "card",
                "transaction": c.transaction,
                "merchant": c.merchant,
                "date": c.date,
                "amount": money(paid.0),
                "currency": paid.1,
                "card_last4": c.card_last4,
            },
        });
        if c.pending {
            row["pending"] = json!(true);
        }
        // The events of its shop in its window: privacy follows each.
        let near: Vec<&str> = evs
            .iter()
            .filter(|ev| {
                on.is_some_and(|on| crate::cards::in_window(ev, on))
                    && crate::cards::of_org(ev, &c.merchant)
            })
            .filter_map(|ev| s(ev, "id"))
            .collect();
        row["events"] = json!(near);
        // The same payment as one the source gives: its organization's, of
        // the same amount, within a few days, not refunded, and not another
        // charge's already.
        let same_as = payments.iter().find(|(r, p)| {
            *p == paid
                && p.0 > 0
                && !refunded.contains(r.id.as_str())
                && !same_taken.contains(r.id.as_str())
                && r.fields
                    .get("provider")
                    .and_then(Value::as_str)
                    .is_some_and(|pr| same_org(&c.merchant, pr))
                && match (on, r.date.as_deref().and_then(day)) {
                    (Some(a), Some(b)) => (a - b).abs() <= crate::cards::NEAR_DAYS,
                    _ => false,
                }
        });
        if let Some((r, _)) = same_as {
            same_taken.insert(r.id.as_str());
            row["same_as"] = json!(r.id);
            out_cards.push(row);
            continue;
        }
        // One of a plan's charges pays the plan's bill, and no visit.
        if let Some(of) = planned.get(cid.as_str()) {
            let mut a = of_plan(of, paid.0, "card");
            a["equals"] = json!("plan");
            row["applied"] = json!([a]);
            out_cards.push(row);
            continue;
        }
        // The claims each visit of its organization it may pay owes: of that
        // organization, else all of them, and none a source's payment met.
        let mut by_share: Vec<(usize, Vec<(usize, &Value)>)> = Vec::new();
        let mut by_claim: Vec<(usize, (usize, &Value))> = Vec::new();
        for (i, ev) in evs.iter().enumerate() {
            let Some(on) = on else { break };
            if !crate::cards::in_window(ev, on) || !crate::cards::of_org(ev, &c.merchant) {
                continue;
            }
            if currency_of(ev) != paid.1 {
                continue;
            }
            let of_org: Vec<(usize, &Value)> = claims_of(ev)
                .filter(|m| s(m, "provider").is_some_and(|pr| same_org(&c.merchant, pr)))
                .map(|m| (i, m))
                .collect();
            let these: Vec<(usize, &Value)> = if of_org.is_empty() {
                claims_of(ev).map(|m| (i, m)).collect()
            } else {
                of_org
            }
            .into_iter()
            .filter(|(_, m)| {
                s(m, "record")
                    .is_some_and(|r| !met_by_records.contains(r) && !card_taken.contains(r))
            })
            .filter(|(_, m)| owed(m).is_some_and(|o| o > 0))
            .collect();
            let total = these
                .iter()
                .try_fold(0i128, |t, (_, m)| t.checked_add(owed(m)?));
            if !these.is_empty() && total == Some(paid.0) {
                by_share.push((i, these));
            } else {
                by_claim.extend(
                    these
                        .into_iter()
                        .filter(|(_, m)| owed(m) == Some(paid.0))
                        .map(|x| (i, x)),
                );
            }
        }
        // What it equals: a visit's whole share, else one claim's share; two
        // of either and it pays neither.
        let chosen: Chosen = match (by_share.as_slice(), by_claim.as_slice()) {
            // Another person's visit fits it too: it is said, naming nobody.
            _ if c.other_person => {
                calls.push(json!({
                    "reason": "card_conflict",
                    "card": cid,
                    "events": [],
                    "other_person": true,
                    "asked": money(paid.0),
                    "currency": paid.1,
                }));
                row["conflict"] = json!(true);
                row["other_person"] = json!(true);
                None
            }
            ([(i, these)], _) => Some((*i, these.clone(), "share")),
            ([], [(i, m)]) => Some((*i, vec![*m], "claim")),
            ([], []) => None,
            _ => {
                let mut events: Vec<&str> = by_share
                    .iter()
                    .map(|(i, _)| *i)
                    .chain(by_claim.iter().map(|(i, _)| *i))
                    .filter_map(|i| s(evs[i], "id"))
                    .collect();
                events.sort_unstable();
                events.dedup();
                calls.push(json!({
                    "reason": "card_conflict",
                    "card": cid,
                    "events": events,
                    "asked": money(paid.0),
                    "currency": paid.1,
                }));
                row["conflict"] = json!(true);
                None
            }
        };
        if let Some((i, these, by)) = chosen {
            let claims: Vec<&str> = these.iter().filter_map(|(_, m)| s(m, "record")).collect();
            let mut a = json!({"event": s(evs[i], "id"), "claims": claims, "amount": money(paid.0), "by": "card", "equals": by});
            if c.pending {
                // Not paid until a settled charge confirms it.
                a["pending"] = json!(true);
            } else {
                card_taken.extend(claims.iter().map(|x| x.to_string()));
                meet(
                    evs,
                    &these,
                    &paid,
                    json!({"from": "card", "card": cid}),
                    "paid_more",
                    cid,
                    met,
                    partial,
                    calls,
                );
            }
            row["applied"] = json!([a]);
        }
        out_cards.push(row);
    }

    let mut out_bills = Vec::new();
    for b in &source_bills {
        let r = b.rec;
        let currency = b
            .owed
            .as_ref()
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| "USD".into());
        let event = match events_of(evs, b.org, b.start).as_slice() {
            [i] => Some(*i),
            _ => None,
        };
        let claim = event.and_then(|i| {
            let ev = evs[i];
            let claims: Vec<&Value> = claims_of(ev).collect();
            let equal: Vec<&&Value> = claims
                .iter()
                .filter(|c| {
                    b.owed.as_ref().is_some_and(|(u, cur)| {
                        *u > 0 && owed(c) == Some(*u) && *cur == currency_of(ev)
                    })
                })
                .collect();
            let by_org: Vec<&&Value> = claims
                .iter()
                .filter(|c| s(c, "provider").is_some_and(|pr| same_org(b.org, pr)))
                .collect();
            match (equal.as_slice(), by_org.as_slice(), claims.as_slice()) {
                ([c], _, _) | ([], [c], _) => Some(**c),
                ([], [], [c]) => Some(*c),
                _ => None,
            }
        });
        if !b.cancelled {
            if let Some(id) = claim.and_then(|c| s(c, "record")) {
                met.insert(id.to_string());
            }
            if let Some(i) = event {
                for c in claims_of(evs[i]) {
                    if s(c, "provider").is_some_and(|pr| same_org(b.org, pr)) {
                        if let Some(id) = s(c, "record") {
                            met.insert(id.to_string());
                        }
                    }
                }
            }
        }
        let mut paid = on_bill.remove(r.id.as_str()).unwrap_or_default();
        in_order(&mut paid);
        let paid_u: i128 = paid
            .iter()
            .filter(|p| s(p, "currency") == Some(currency.as_str()))
            .filter_map(|p| s(p, "amount").and_then(units))
            .sum();
        let mut row = Map::new();
        row.insert("record".into(), json!(r.id));
        row.insert("organization".into(), json!(field(r, "provider")));
        row.insert("title".into(), json!(r.display));
        row.insert("date".into(), json!(r.date));
        row.insert("currency".into(), json!(currency));
        if let Some(st) = &r.status {
            row.insert("status".into(), json!(st));
        }
        if let Some((u, _)) = &b.owed {
            row.insert("amount_due".into(), json!(money(*u)));
        }
        for k in ["account", "service_period", "insurer_claim"] {
            if let Some(v) = r.fields.get(k) {
                row.insert(k.into(), v.clone());
            }
        }
        // Its lines' amounts with two places, as every amount here has.
        if let Some(lines) = r.fields.get("lines").and_then(Value::as_array) {
            let lines: Vec<Value> = lines
                .iter()
                .map(|l| {
                    let mut l = l.clone();
                    for a in l.as_object_mut().into_iter().flat_map(|o| o.values_mut()) {
                        let u = a.get("amount").and_then(Value::as_str).and_then(units);
                        if let (Some(u), Some(o)) = (u, a.as_object_mut()) {
                            o.insert("amount".into(), json!(money(u)));
                        }
                    }
                    l
                })
                .collect();
            row.insert("lines".into(), json!(lines));
        }
        if !r.documents.is_empty() {
            row.insert("papers".into(), json!(r.documents));
        }
        if let Some(i) = event {
            row.insert("event".into(), json!(s(evs[i], "id")));
        }
        if let Some(c) = claim {
            row.insert("claim".into(), json!(s(c, "record")));
            if let Some(v) = s(c, "you_owe") {
                row.insert("claim_you_owe".into(), json!(v));
            }
        }
        row.insert("paid".into(), json!(paid));
        row.insert("paid_total".into(), json!(money(paid_u)));
        // What is still owed is the source's own figure, net of the payments
        // it knows: the household marks none on it (`mark_paid`).
        let plan = on_plan.get(&r.id);
        let done = plan.is_some_and(|m| m.completed().is_some());
        let settled = b.settled || b.cancelled || done;
        let left = if settled {
            0
        } else {
            b.owed.as_ref().map_or(0, |(u, _)| *u).max(0)
        };
        if let Some(m) = plan {
            row.insert("plan".into(), m.json());
        }
        row.insert("left".into(), json!(money(left)));
        row.insert("settled".into(), json!(settled));
        let due = b
            .owed
            .as_ref()
            .filter(|(_, c)| *c == currency)
            .map(|(u, _)| *u);
        let claim_owed = claim.and_then(owed);
        // What it asks in all, beside the claim's share: `owed` is net of the
        // payments the source knows, so they are added back, unless it gives
        // the patient's share itself.
        let in_currency = |a: &Option<(i128, String)>| {
            a.as_ref().filter(|(_, c)| *c == currency).map(|(u, _)| *u)
        };
        // Added back are the payments that name it, not one put on it for
        // equalling it, which its source may not have netted yet.
        let named_u = paid_u.saturating_sub(by_equal.get(r.id.as_str()).copied().unwrap_or(0));
        let asked_in_all = in_currency(&b.patient_responsibility).or_else(|| {
            due.map(|d| d.saturating_add(in_currency(&b.patient_paid).unwrap_or(named_u)))
        });
        let reason = match (asked_in_all, claim_owed) {
            _ if plan.is_some() => None,
            (Some(d), Some(o)) if d > o => Some("asks_more"),
            (Some(d), Some(o)) if 0 < d && d < o => Some("asks_less"),
            _ => None,
        };
        if let Some(reason) = reason.filter(|_| !settled) {
            calls.push(json!({
                "reason": reason,
                "bill": r.id,
                "claim": claim.and_then(|c| s(c, "record")),
                "event": event.and_then(|i| s(evs[i], "id")),
                "asked": due.map(money),
                "asked_in_all": asked_in_all.map(money),
                "owed": claim_owed.map(money),
                "currency": currency,
            }));
        }
        if let Some(plan) = plan.filter(|_| !settled) {
            let claim = claim.and_then(|c| s(c, "record"));
            calls.extend(missed_call(
                plan,
                &r.id,
                claim,
                event.and_then(|i| s(evs[i], "id")),
            ));
        }
        out_bills.push((r.id.clone(), Value::Object(row)));
    }
    FromRecords {
        bills: out_bills,
        payments: out_payments,
        self_paid,
        cards: out_cards,
    }
}

/// The entry of `applied` of what a plan's payment paid.
fn of_plan(of: &Planned, u: i128, by: &str) -> Value {
    let mut a = json!({"bill": of.bill, "plan": of.plan, "amount": money(u), "by": by});
    if of.pending {
        a["pending"] = json!(true);
    } else if !of.counted {
        // Another payment the plan has tells of the same one.
        a["counted"] = json!(false);
    }
    a
}

/// The call a plan's missed payments are worth, if it missed any.
fn missed_call(
    plan: &crate::plans::Matched,
    bill: &str,
    claim: Option<&str>,
    event: Option<&str>,
) -> Option<Value> {
    let missed = plan.missed();
    let days: Vec<String> = missed.iter().map(|d| crate::events::iso(d.on)).collect();
    (!days.is_empty()).then(|| {
        json!({
            "reason": "plan_missed",
            "bill": bill,
            "plan": plan.plan.id,
            "claim": claim,
            "event": event,
            "missed": days,
            "asked": money(missed.iter().map(|d| d.amount).sum()),
            "currency": plan.plan.amount.currency,
        })
    })
}

/// The bills a `bills.json` says are entered in error, by document id, and
/// whether the household marked a payment on it.
pub fn lost(bills: &Value) -> BTreeMap<&str, bool> {
    let gone = bills["in_error"].as_object().into_iter().flatten();
    gone.filter(|(_, g)| g["as"] == "bill")
        .map(|(id, g)| {
            let mut paid = g["not_applied"].as_array().into_iter().flatten();
            (id.as_str(), paid.any(|x| x["from"] == "household"))
        })
        .collect()
}

/// The payments the household marked that are not applied, by id: kept on
/// a bill entered in error, or marked on a source's bill's statement.
pub fn not_applied(bills: &Value) -> BTreeSet<&str> {
    let gone = bills["in_error"].as_object().into_iter().flatten();
    let on_source = bills["marked_on_source"].as_array().into_iter().flatten();
    gone.flat_map(|(_, g)| g["not_applied"].as_array().into_iter().flatten())
        .chain(on_source)
        .filter_map(|x| s(x, "id"))
        .collect()
}

/// How many payments, marked or by receipt, are kept on the bill a paper
/// entered in error is of, and not applied.
pub fn not_applied_on(bills: &Value, paper: &str) -> usize {
    let gone = &bills["in_error"];
    let of = s(&gone[paper], "bill").unwrap_or(paper);
    gone[of]["not_applied"].as_array().map_or(0, Vec::len)
}

/// What a page says of the bills entered in error it does not show, of those
/// it may.
pub fn in_error(bills: &Value, may_show: &dyn Fn(&str) -> bool) -> Option<String> {
    let lost = lost(bills);
    let shown = || lost.iter().filter(|(id, _)| may_show(id));
    let n = shown().count();
    (n > 0).then(|| in_error_line(n, shown().filter(|(_, paid)| **paid).count()))
}

/// The same of `n` bills, `paid` of them with a payment the household marked.
pub fn in_error_line(n: usize, paid: usize) -> String {
    let bills = if n == 1 { "bill" } else { "bills" };
    match paid {
        0 => format!("{n} {bills} entered in error, not shown"),
        1 if n == 1 => "1 bill entered in error, with a payment you marked".into(),
        _ if paid == n => format!("{n} bills entered in error, each with a payment you marked"),
        _ => format!("{n} {bills} entered in error, {paid} with a payment you marked"),
    }
}

/// The pairs of documents a `bills.json` ties to one balance: a bill and its
/// copy, a bill and the one that supersedes it, a bill and the one whose plan
/// pays it, a bill and its plan's agreement, a receipt and the bill it pays.
pub fn ties(bills: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pair = |a: &str, b: Option<&str>| out.extend(b.map(|b| (a.to_string(), b.to_string())));
    for (id, b) in bills["bills"].as_object().into_iter().flatten() {
        pair(id, b["superseded_by"].as_str());
        pair(id, b["plan_on"].as_str());
        // Its agreement names the bill: it follows a paper bill both ways,
        // and a source's bill by `record_ties`.
        if b.get("record").is_none() {
            pair(id, b["plan"]["agreement"].as_str());
        }
        for c in b["copies"].as_array().into_iter().flatten() {
            pair(id, c.as_str());
        }
    }
    for r in bills["receipts"].as_array().into_iter().flatten() {
        if let Some(d) = r["document"].as_str() {
            pair(d, r["bill"].as_str());
        }
    }
    out
}

/// What a source's bill (a row keyed by its `record`) is of, as `(of, bill)`:
/// the claim it bills and its event; and what a payment paid, as `(of,
/// payment)`: the bill or event it was matched to. Privacy follows each.
pub fn record_ties(bills: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // A card charge is private with any event of its shop in its window, and
    // with the source's payment it is the same as.
    for c in bills["cards"].as_array().into_iter().flatten() {
        let Some(id) = s(c, "card") else { continue };
        let near = c["events"].as_array().into_iter().flatten();
        for of in near.filter_map(Value::as_str).chain(s(c, "same_as")) {
            out.push((of.to_string(), id.to_string()));
        }
    }
    let cards = bills["cards"].as_array().into_iter().flatten();
    for p in bills["payments"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(cards)
    {
        // A source's payment record, or a card charge (`c_…`).
        let Some(id) = s(p, "record").or_else(|| s(p, "card")) else {
            continue;
        };
        for a in p["applied"].as_array().into_iter().flatten() {
            for k in ["bill", "event"] {
                if let Some(of) = s(a, k) {
                    out.push((of.to_string(), id.to_string()));
                }
            }
        }
    }
    for (id, b) in bills["bills"].as_object().into_iter().flatten() {
        if b.get("record").is_none() {
            continue;
        }
        for k in ["claim", "event"] {
            if let Some(of) = b[k].as_str() {
                out.push((of.to_string(), id.clone()));
            }
        }
        if let Some(agreement) = b["plan"]["agreement"].as_str() {
            out.push((id.clone(), agreement.to_string()));
        }
    }
    out
}

/// The bills a `bills.json` says are settled, by document id.
pub fn settled(bills: &Value) -> BTreeSet<String> {
    bills["bills"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, b)| b["settled"] == true)
        .map(|(id, _)| id.clone())
        .collect()
}

/// The bills a `bills.json` says a plan pays with no payment missed, by id:
/// on the plan themselves, or a later statement of one that is.
pub fn agreed(bills: &Value) -> BTreeSet<String> {
    let of = bills["bills"].as_object();
    let well = |b: &Value| b.get("plan").is_some_and(|p| p["missed"] == 0);
    of.into_iter()
        .flatten()
        .filter(|(_, b)| {
            well(b)
                || b["plan_on"]
                    .as_str()
                    .is_some_and(|o| well(&bills["bills"][o]))
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The person's `bills.json` as `medrec views write` would write it now.
pub fn of_person(
    folder: &crate::folder::Folder,
    h: &crate::model::Household,
    p: &Person,
) -> Result<Value, pk_cli_core::CliError> {
    let events = crate::events::of_person(folder, h, p)?;
    let idx = folder.index(p)?;
    // A marks file that does not read is left out, and the bills say so.
    let marks = folder.marks_if_readable(p)?;
    let unread = marks.is_none();
    let m = marks.unwrap_or_else(|| crate::marks::Marks::new(&p.id));
    let texts = folder.text(p)?;
    let mut v = build_with(p, &idx, &texts, &events, &m.payments, &m.cards, &m.plans);
    if unread {
        v["marks_unreadable"] = Value::Bool(true);
    }
    Ok(v)
}

/// Why a source's bill, or a statement it lists, takes no payment marked.
pub const FROM_SOURCE: &str = "is a bill its source gives with its payments";

/// Mark a bill paid: `amount` on `on`. The same payment again (the same
/// bill, day and amount) changes nothing, and neither does a request whose
/// payment was taken back.
pub fn mark_paid(
    folder: &crate::folder::Folder,
    p: &Person,
    document: &str,
    on: &str,
    amount: &Amount,
    by: Option<&str>,
    request: Option<&str>,
) -> Result<Marked, Failed> {
    use pk_cli_core::CliError;
    if day(on).is_none() {
        return Err(Failed::Refused(CliError::Usage(format!(
            "`{}` is not a date (YYYY-MM-DD)",
            crate::printable(on)
        ))));
    }
    if !units(&amount.amount).is_some_and(|u| u > 0)
        || amount.amount.split('.').nth(1).is_some_and(|c| c.len() > 2)
    {
        return Err(Failed::Refused(CliError::Usage(format!(
            "`{}` is not an amount above zero with at most two places",
            crate::printable(&amount.amount)
        ))));
    }
    let idx = folder.index(p).map_err(failed(RECORDS))?;
    // A source's bill gives its own payments: the household marks none on
    // it or a statement it lists, which the source would net again.
    let source = idx.records.iter().find(|r| {
        r.kind == "bill" && (r.id == document || r.documents.iter().any(|d| d == document))
    });
    if let Some(r) = source {
        return Err(Failed::FromSource(format!(
            "{} {FROM_SOURCE} ({}): import from it again for a payment it has",
            crate::printable(document),
            crate::printable(&r.id)
        )));
    }
    if crate::ids::is_valid("r", document) {
        return Err(Failed::Refused(CliError::Usage(format!(
            "{} is not a source's bill",
            crate::printable(document)
        ))));
    }
    let Some(d) = idx.documents.iter().find(|d| d.id == document) else {
        return Err(Failed::Refused(CliError::NotFound(format!(
            "{} has no document {}",
            crate::printable(&p.name),
            crate::printable(document)
        ))));
    };
    if d.doc_type.as_deref() != Some("bill") {
        return Err(Failed::Refused(CliError::Usage(format!(
            "{} is not a bill",
            crate::printable(document)
        ))));
    }
    let amount = Amount {
        amount: decimal(units(&amount.amount).unwrap_or(0)),
        currency: amount.currency.clone(),
    };
    let mut o = folder.marks(p).map_err(failed(READ))?;
    if let Some(pm) = o
        .payments
        .iter()
        .find(|pm| pm.document == document && pm.on == on && pm.amount == amount)
    {
        return Ok(Marked::Already(pm.clone()));
    }
    if request.is_some_and(|r| o.payments_undone.iter().any(|u| u.request == r)) {
        return Ok(Marked::TakenBack);
    }
    let pm = Payment {
        id: crate::ids::new("o"),
        document: document.into(),
        on: on.into(),
        amount,
        at: crate::refresh::time::fmt(crate::refresh::time::now()),
        by: by.map(str::to_string),
        request: request.map(str::to_string),
    };
    o.payments.push(pm.clone());
    folder.save_marks(p, &o).map_err(failed(WRITE))?;
    Ok(Marked::Recorded(pm))
}

/// Drop a marked payment by its id; refused when the person has none of it.
pub fn undo(folder: &crate::folder::Folder, p: &Person, id: &str) -> Result<Payment, Failed> {
    use crate::refresh::time;
    let mut o = folder.marks(p).map_err(failed(READ))?;
    let Some(i) = o.payments.iter().position(|pm| pm.id == id) else {
        return Err(Failed::Refused(pk_cli_core::CliError::NotFound(format!(
            "no payment {}",
            crate::printable(id)
        ))));
    };
    let pm = o.payments.remove(i);
    let now = time::now();
    o.payments_undone
        .retain(|u| now - time::parse(&u.at).unwrap_or(0) < crate::marks::UNDONE_KEEP_SECS);
    if let Some(request) = &pm.request {
        o.payments_undone.push(Undone {
            request: request.clone(),
            at: time::fmt(now),
            other: serde_json::Map::new(),
        });
    }
    folder.save_marks(p, &o).map_err(failed(WRITE))?;
    Ok(pm)
}

/// A source's bills and payments in the person's events (0.9.17 and later),
/// once the bills are built, since the bills place them:
///
/// - B1: a source's bill joins the event its row names;
/// - B2: a paper the bill lists, or the member it is a copy in, joins that
///   event, leaving any other a date put it in, and is in none when the bill
///   is in none;
/// - B3: a payment joins each event its `applied` reaches: its bill's, the
///   event itself, or the one with the visit it names.
///
/// A paper a household decision names (`decided`) stays where the decisions
/// put it. A cancelled bill's members say so, and count as no bill. An event
/// so changed expects a bill only when none is in it, and its confidence and
/// status follow its members.
pub fn into_events(
    events: &mut Value,
    bills: &Value,
    idx: &PersonIndex,
    decided: &BTreeSet<String>,
) {
    let mut labels = BTreeMap::new();
    crate::events::labels_of(idx, &mut labels);
    let labelled = |mut m: Value, id: &str| {
        if let Some((title, date)) = labels.get(id) {
            m["title"] = json!(title);
            if let Some(d) = date {
                m["date"] = json!(d);
            }
        }
        m
    };
    let Some(evs) = events.get_mut("events").and_then(Value::as_array_mut) else {
        return;
    };
    let at = |evs: &[Value], id: &str| evs.iter().position(|e| s(e, "id") == Some(id));
    // A member that is `id`, or holds it among its copies.
    let is = |m: &Value, key: &str, id: &str| {
        s(m, key) == Some(id)
            || (key == "document"
                && m["copies"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|x| x.as_str() == Some(id))))
    };
    let has = |ev: &Value, key: &str, id: &str| {
        ev["members"]
            .as_array()
            .is_some_and(|ms| ms.iter().any(|m| is(m, key, id)))
    };
    let mut touched: BTreeSet<usize> = BTreeSet::new();
    // The papers a source's bill lists: none of them waits on a choice.
    let mut listed: Vec<String> = Vec::new();
    let mut source_bills: Vec<(&String, &Value)> = bills["bills"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| id.starts_with("r_"))
        .collect();
    source_bills.sort_by_key(|(id, _)| *id);
    // Each listed paper once, by the bill that places it: a live bill before
    // a cancelled one, then one with an event before one with none, then the
    // first by id. It is cancelled only when every bill listing it is.
    // Keyed by the member holding it: the paper itself, or the one it was
    // folded into as a copy (D6), so two copies of one paper are one.
    let mut papers: BTreeMap<String, (Option<usize>, &str, bool)> = BTreeMap::new();
    let mut order: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    // In the order the bills list them.
    let mut seen: Vec<String> = Vec::new();
    for (_, row) in &source_bills {
        let i = s(row, "event").and_then(|e| at(evs, e));
        let conf = if row.get("claim").is_some() {
            "sure"
        } else {
            "likely"
        };
        let cancelled = s(row, "status") == Some("cancelled");
        let rank = (!cancelled, i.is_some());
        for d in row["papers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            listed.push(d.to_string());
            let key = evs
                .iter()
                .flat_map(|ev| ev["members"].as_array().into_iter().flatten())
                .find(|m| is(m, "document", d))
                .and_then(|m| s(m, "document"))
                .unwrap_or(d)
                .to_string();
            match papers.get_mut(&key) {
                None => {
                    seen.push(key.clone());
                    papers.insert(key.clone(), (i, conf, cancelled));
                    order.insert(key, rank);
                }
                Some(was) => {
                    let all_cancelled = was.2 && cancelled;
                    if rank > order[&key] {
                        *was = (i, conf, all_cancelled);
                        order.insert(key, rank);
                    } else {
                        was.2 = all_cancelled;
                    }
                }
            }
        }
    }
    for d in &seen {
        let d = d.as_str();
        let (i, conf, cancelled) = papers[d];
        let mark = |m: &mut Value| {
            if cancelled {
                m["cancelled"] = Value::Bool(true);
            }
        };
        // The member that is the paper or holds it as a copy: one a
        // household decision placed, or that names any of its papers,
        // stays where the decisions put it, cancelled when its bill is.
        let holder = evs.iter().enumerate().find_map(|(j, ev)| {
            ev["members"]
                .as_array()
                .and_then(|ms| ms.iter().position(|m| is(m, "document", d)))
                .map(|k| (j, k))
        });
        let held = holder.is_some_and(|(j, k)| {
            let m = &evs[j]["members"][k];
            s(m, "rule") == Some("household")
                || s(m, "document").is_some_and(|x| decided.contains(x))
                || m["copies"].as_array().is_some_and(|c| {
                    c.iter()
                        .filter_map(Value::as_str)
                        .any(|x| decided.contains(x))
                })
        });
        if decided.contains(d) || held {
            if let (true, Some((j, k))) = (cancelled, holder) {
                mark(&mut evs[j]["members"][k]);
                touched.insert(j);
            }
            continue;
        }
        if let Some(i) = i.filter(|&i| has(&evs[i], "document", d)) {
            // Already in the bill's event, by its date: it is the bill's
            // paper, cancelled when the bill is.
            if let Some(m) = evs[i]["members"]
                .as_array_mut()
                .and_then(|ms| ms.iter_mut().find(|m| is(m, "document", d)))
            {
                mark(m);
            }
            touched.insert(i);
            continue;
        }
        let mut paper = None;
        for (j, ev) in evs.iter_mut().enumerate() {
            let Some(ms) = ev.get_mut("members").and_then(Value::as_array_mut) else {
                continue;
            };
            if let Some(p) = ms.iter().position(|m| is(m, "document", d)) {
                paper = Some(ms.remove(p));
                touched.insert(j);
            }
        }
        let Some(i) = i else { continue };
        let mut m = paper.unwrap_or_else(|| {
            labelled(json!({"document": d, "kind": "bill", "role": "paper"}), d)
        });
        m["rule"] = json!("B2");
        m["confidence"] = json!(conf);
        mark(&mut m);
        if let Some(ms) = evs[i]["members"].as_array_mut() {
            ms.push(m);
        }
        touched.insert(i);
    }
    for (id, row) in source_bills {
        let i = s(row, "event").and_then(|e| at(evs, e));
        let conf = if row.get("claim").is_some() {
            "sure"
        } else {
            "likely"
        };
        let cancelled = s(row, "status") == Some("cancelled");
        let mark = |m: &mut Value| {
            if cancelled {
                m["cancelled"] = Value::Bool(true);
            }
        };
        if let Some(i) = i {
            // A decision from before 0.9.17 that put the bill elsewhere: it
            // is where its row places it, and in no other event.
            for (j, ev) in evs.iter_mut().enumerate() {
                if j == i {
                    continue;
                }
                if let Some(ms) = ev.get_mut("members").and_then(Value::as_array_mut) {
                    let before = ms.len();
                    ms.retain(|m| s(m, "record") != Some(id));
                    if ms.len() != before {
                        touched.insert(j);
                    }
                }
            }
            if !has(&evs[i], "record", id) {
                let mut m = labelled(
                    json!({"record": id, "kind": "bill", "role": "bill", "rule": "B1", "confidence": conf}),
                    id,
                );
                mark(&mut m);
                if let Some(ms) = evs[i]["members"].as_array_mut() {
                    ms.push(m);
                }
                touched.insert(i);
            }
        }
    }
    for p in bills["payments"].as_array().into_iter().flatten() {
        let Some(id) = s(p, "record") else { continue };
        let mut these: BTreeSet<usize> = BTreeSet::new();
        for a in p["applied"].as_array().into_iter().flatten() {
            let i = if let Some(b) = s(a, "bill") {
                s(&bills["bills"][b], "event").and_then(|e| at(evs, e))
            } else if let Some(e) = s(a, "event") {
                at(evs, e)
            } else if let Some(v) = s(a, "visit") {
                evs.iter().position(|ev| has(ev, "record", v))
            } else {
                None
            };
            these.extend(i);
        }
        // As a bill: a decision elsewhere gives way to where it paid.
        if !these.is_empty() {
            for (j, ev) in evs.iter_mut().enumerate() {
                if these.contains(&j) {
                    continue;
                }
                if let Some(ms) = ev.get_mut("members").and_then(Value::as_array_mut) {
                    let before = ms.len();
                    ms.retain(|m| s(m, "record") != Some(id));
                    if ms.len() != before {
                        touched.insert(j);
                    }
                }
            }
        }
        for i in these {
            if has(&evs[i], "record", id) {
                continue;
            }
            let m = labelled(
                json!({"record": id, "kind": "payment", "role": "payment", "rule": "B3", "confidence": "likely"}),
                id,
            );
            if let Some(ms) = evs[i]["members"].as_array_mut() {
                ms.push(m);
            }
            touched.insert(i);
        }
    }
    for i in touched {
        settle_bill(&mut evs[i]);
    }
    if let Some(pending) = events.get_mut("pending").and_then(Value::as_array_mut) {
        pending.retain(|p| s(p, "document").is_none_or(|d| !listed.iter().any(|x| x == d)));
    }
}

/// [`build`] of every item the person has, entered in error too: the bills
/// that place a source's in the events with all of them (`events::Built::whole`).
pub fn build_whole(p: &Person, idx: &PersonIndex, texts: &PersonText, events: &Value) -> Value {
    table(p, idx, idx, texts, events, Household::default())
}

/// An event's expected bill, confidence and status once its members
/// changed (`into_events`).
fn settle_bill(ev: &mut Value) {
    let members = ev["members"].as_array().cloned().unwrap_or_default();
    let billed = members.iter().filter(|m| m["cancelled"] != true).any(|m| {
        let kind = s(m, "kind");
        (m.get("document").is_some() && matches!(kind, Some("bill" | "receipt")))
            || (m.get("record").is_some() && kind == Some("bill"))
    });
    let owes = ev
        .pointer("/money/you_owe")
        .and_then(Value::as_str)
        .and_then(units)
        .is_some_and(|u| u > 0);
    let kind = s(ev, "kind").unwrap_or("");
    let mut expected: Vec<Value> = ev["expected"].as_array().cloned().unwrap_or_default();
    let since = expected
        .iter()
        .find(|x| s(x, "what") == Some("bill"))
        .and_then(|x| x.get("since").cloned())
        .or_else(|| ev.get("end").cloned());
    expected.retain(|x| s(x, "what") != Some("bill"));
    if owes && !billed && !matches!(kind, "fill" | "vaccine") {
        expected.push(json!({"what": "bill", "why": "No bill filed yet.", "since": since}));
    }
    let rank = |c: Option<&str>| match c {
        Some("unsure") => 0,
        Some("likely") => 1,
        _ => 2,
    };
    let conf = members
        .iter()
        .map(|m| rank(s(m, "confidence")))
        .min()
        .unwrap_or(2);
    let conf = ["unsure", "likely", "sure"][conf];
    let o = ev.as_object_mut().expect("an event is an object");
    o.insert("confidence".into(), json!(conf));
    let status = if conf == "unsure" {
        "unsure"
    } else if !expected.is_empty() {
        "waiting"
    } else {
        "complete"
    };
    o.insert("status".into(), json!(status));
    if expected.is_empty() {
        o.remove("expected");
    } else {
        o.insert("expected".into(), json!(expected));
    }
}

#[cfg(test)]
mod tests {

    /// A charge another person's visit fits too pays neither: it is a
    /// conflict that names no event, so nothing of the other is told.
    #[test]
    fn a_charge_two_people_fit_pays_neither() {
        let clinic = "Example Valley Clinic";
        let events = json!({"events": [{"id": "e_oneaaaaaaaaaaaaaaaaa", "kind": "office",
            "start": "2024-05-06", "end": "2024-05-06", "place": clinic, "confidence": "sure",
            "status": "complete", "money": {"currency": "USD"},
            "members": [{"record": "r_oneclaimaaaaaaaaaaaa", "kind": "claim", "role": "office",
                "rule": "C1", "confidence": "sure", "provider": clinic, "you_owe": "25.00"}]}]});
        let card = crate::cards::Charge {
            transaction: "tx-shared".into(),
            merchant: clinic.into(),
            date: "2024-05-08".into(),
            amount: Amount {
                amount: "25.00".into(),
                currency: "USD".into(),
            },
            card_last4: None,
            pending: false,
            other_person: true,
        };
        let v = build_with(
            &person(),
            &PersonIndex::new("p_test"),
            &PersonText::new("p_test"),
            &events,
            &[],
            std::slice::from_ref(&card),
            &[],
        );
        let row = &v["cards"][0];
        assert_eq!(
            (&row["conflict"], &row["other_person"]),
            (&json!(true), &json!(true)),
            "{v}"
        );
        assert!(row.get("applied").is_none(), "{v}");
        let call = v["worth_a_call"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["reason"] == "card_conflict")
            .unwrap_or_else(|| panic!("{v}"));
        assert_eq!(
            (&call["events"], &call["other_person"]),
            (&json!([]), &json!(true))
        );
        let m = crate::cards::matched(&v);
        assert_eq!((m.conflict, m.other_person), (1, 1));
    }

    /// A card charge pays the visit of its shop whose share it equals, from
    /// the visit's day to 30 days after; else the one claim it equals, the
    /// rest still owed. Two visits it fits are a conflict, a pending one is
    /// only pending, and one it fits none of pays nothing.
    #[test]
    fn a_card_charge_pays_the_visit_whose_share_it_equals() {
        let claim = |id: &str, org: &str, owe: &str| {
            json!({"record": id, "kind": "claim", "role": "office", "rule": "C1",
                   "confidence": "sure", "provider": org, "you_owe": owe})
        };
        let ev = |id: &str, day: &str, org: &str, claims: Vec<Value>| {
            json!({"id": id, "kind": "office", "start": day, "end": day, "place": org,
                   "confidence": "sure", "status": "complete",
                   "money": {"currency": "USD"}, "members": claims})
        };
        let (clinic, dental) = ("Example Valley Clinic", "Example Lake Dental");
        let events = json!({"events": [
            ev("e_oneaaaaaaaaaaaaaaaaa", "2024-05-06", clinic, vec![claim("r_oneclaimaaaaaaaaaaaa", clinic, "25.00")]),
            ev("e_twoaaaaaaaaaaaaaaaaa", "2024-05-20", clinic, vec![
                claim("r_twoclaimaaaaaaaaaaaa", clinic, "30.00"),
                claim("r_twoclaimbaaaaaaaaaaa", clinic, "15.00")]),
            ev("e_threeaaaaaaaaaaaaaaa", "2024-06-03", dental, vec![claim("r_threeclaimaaaaaaaaaa", dental, "40.00")]),
            ev("e_fouraaaaaaaaaaaaaaaa", "2024-06-10", dental, vec![claim("r_fourclaimaaaaaaaaaaa", dental, "40.00")]),
        ]});
        let charge =
            |tx: &str, shop: &str, day: &str, amount: &str, pending: bool| crate::cards::Charge {
                transaction: tx.into(),
                merchant: shop.into(),
                date: day.into(),
                amount: Amount {
                    amount: amount.into(),
                    currency: "USD".into(),
                },
                card_last4: Some("0000".into()),
                pending,
                other_person: false,
            };
        let cards = [
            charge("tx-one", clinic, "2024-05-08", "25.00", false),
            // The claim tx-one met is taken: a second charge of it pays none.
            charge("tx-one-again", clinic, "2024-05-09", "25.00", false),
            charge("tx-pending", clinic, "2024-05-22", "45.00", true),
            charge("tx-part", clinic, "2024-05-25", "15.00", false),
            charge("tx-both", dental, "2024-06-12", "40.00", false),
            charge("tx-none", clinic, "2024-05-26", "99.00", false),
            charge("tx-late", dental, "2024-08-01", "40.00", false),
        ];
        let v = build_with(
            &person(),
            &PersonIndex::new("p_test"),
            &PersonText::new("p_test"),
            &events,
            &[],
            &cards,
            &[],
        );
        let row = |tx: &str| {
            v["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["evidence"]["transaction"] == tx)
                .unwrap_or_else(|| panic!("{tx}: {v}"))
                .clone()
        };
        let one = row("tx-one");
        assert_eq!(one["card"], json!(cards[0].id("p_test")));
        assert_eq!(
            one["evidence"],
            json!({"source": "card", "transaction": "tx-one", "merchant": clinic, "date": "2024-05-08",
                   "amount": "25.00", "currency": "USD", "card_last4": "0000"})
        );
        assert_eq!(
            one["applied"],
            json!([{"event": "e_oneaaaaaaaaaaaaaaaaa", "claims": ["r_oneclaimaaaaaaaaaaaa"],
                    "amount": "25.00", "by": "card", "equals": "share"}])
        );
        let pending = row("tx-pending");
        assert_eq!(pending["pending"], true);
        assert_eq!(pending["applied"][0]["event"], "e_twoaaaaaaaaaaaaaaaaa");
        assert_eq!(pending["applied"][0]["pending"], true);
        let part = row("tx-part");
        assert_eq!(
            part["applied"][0]["claims"],
            json!(["r_twoclaimbaaaaaaaaaaa"])
        );
        assert_eq!(part["applied"][0]["equals"], "claim");
        assert_eq!(row("tx-both")["conflict"], true);
        assert!(row("tx-none").get("applied").is_none());
        assert!(row("tx-late").get("applied").is_none(), "past the 30 days");
        let calls = v["worth_a_call"].as_array().unwrap();
        let conflict = calls
            .iter()
            .find(|c| c["reason"] == "card_conflict")
            .unwrap();
        assert_eq!(
            conflict["events"],
            json!(["e_fouraaaaaaaaaaaaaaaa", "e_threeaaaaaaaaaaaaaaa"])
        );
        // Met: the first visit's claim and the one claim of the second; the
        // pending charge meets nothing.
        let nb: Vec<&str> = v["not_billed"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|n| n["claims"].as_array().unwrap())
            .filter_map(Value::as_str)
            .collect();
        assert!(!nb.contains(&"r_oneclaimaaaaaaaaaaaa"), "{v}");
        assert!(!nb.contains(&"r_twoclaimbaaaaaaaaaaa"), "{v}");
        assert!(nb.contains(&"r_twoclaimaaaaaaaaaaaa"), "{v}");
        assert_eq!(
            crate::cards::matched(&v),
            crate::cards::Matched {
                kept: 7,
                matched: 1,
                partial: 1,
                pending: 1,
                conflict: 1,
                other_person: 0,
                plan: 0,
                same_as_payment: 0,
                unmatched: 3,
                claims_met: 2,
            }
        );
        // Privacy follows each to its event.
        let ties = record_ties(&v);
        assert!(ties.contains(&("e_oneaaaaaaaaaaaaaaaaa".to_string(), cards[0].id("p_test"))));
        assert!(row("tx-one-again").get("applied").is_none());
        // A charge that pays none is private with each visit of its shop in
        // its window, and a conflict with each it fits.
        let tie = |ev: &str, tx: &str| {
            let id = cards
                .iter()
                .find(|c| c.transaction == tx)
                .unwrap()
                .id("p_test");
            ties.contains(&(ev.to_string(), id))
        };
        assert!(
            tie("e_oneaaaaaaaaaaaaaaaaa", "tx-none") && tie("e_twoaaaaaaaaaaaaaaaaa", "tx-none")
        );
        assert!(
            tie("e_threeaaaaaaaaaaaaaaa", "tx-both") && tie("e_fouraaaaaaaaaaaaaaaa", "tx-both")
        );
        assert!(!tie("e_threeaaaaaaaaaaaaaaa", "tx-one"));
    }

    /// A source's bill, the paper it lists and its payments join the bill's
    /// event; the paper leaves the event its date put it in, which then
    /// expects a bill again, and the bill's event no longer does.
    #[test]
    fn a_sources_bill_its_paper_and_payments_join_its_event() {
        let ev = |id: &str, end: &str, members: Value, expected: Value| {
            json!({"id": id, "kind": "office", "start": end, "end": end,
                   "confidence": "sure", "status": "waiting",
                   "money": {"currency": "USD", "you_owe": "30.00"},
                   "members": members, "expected": expected})
        };
        let claim = |id: &str| json!({"record": id, "kind": "claim", "role": "office", "rule": "C1", "confidence": "sure"});
        let wanted =
            |since: &str| json!([{"what": "bill", "why": "No bill filed yet.", "since": since}]);
        let mut events = json!({"events": [
            ev("e_firstaaaaaaaaaaaaaaa", "2024-09-03",
               json!([claim("r_firstclaimaaaaaaaaaa"), {"record": "r_firstvisitaaaaaaaaaa", "kind": "encounter", "role": "visit", "rule": "E1", "confidence": "sure"}]),
               wanted("2024-09-03")),
            ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
               json!([claim("r_secondclaimaaaaaaaaa"),
                      {"document": "d_statementaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure"}]),
               json!([])),
        ], "pending": [{"document": "d_otherpaperaaaaaaaaaa", "could_join": [], "rule": "D4"}]});
        let bills = json!({
            "bills": {
                "r_sourcebillaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa", "claim": "r_firstclaimaaaaaaaaaa",
                    "papers": ["d_statementaaaaaaaaaaa", "d_otherpaperaaaaaaaaaa"]},
                "d_scannedaaaaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa"},
            },
            "payments": [
                {"record": "r_paybybillaaaaaaaaaaa", "applied": [{"bill": "r_sourcebillaaaaaaaaaa", "amount": "10.00", "by": "detail"}]},
                {"record": "r_paybyvisitaaaaaaaaaa", "applied": [{"visit": "r_firstvisitaaaaaaaaaa", "by": "detail"}]},
                {"record": "r_selfpaidaaaaaaaaaaaa", "self_paid": true},
            ],
        });
        into_events(&mut events, &bills, &index(), &BTreeSet::new());
        let first = &events["events"][0];
        let ids: Vec<(&str, &str)> = first["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    s(m, "record").or(s(m, "document")).unwrap(),
                    s(m, "rule").unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            [
                ("r_firstclaimaaaaaaaaaa", "C1"),
                ("r_firstvisitaaaaaaaaaa", "E1"),
                ("d_statementaaaaaaaaaaa", "B2"),
                ("d_otherpaperaaaaaaaaaa", "B2"),
                ("r_sourcebillaaaaaaaaaa", "B1"),
                ("r_paybybillaaaaaaaaaaa", "B3"),
                ("r_paybyvisitaaaaaaaaaa", "B3"),
            ],
            "{first}"
        );
        assert!(first.get("expected").is_none(), "{first}");
        assert_eq!(
            (&first["status"], &first["confidence"]),
            (&json!("complete"), &json!("likely"))
        );
        // The other visit lost its only paper: it expects a bill again.
        let second = &events["events"][1];
        assert_eq!(second["members"].as_array().unwrap().len(), 1, "{second}");
        assert_eq!(second["expected"], wanted("2024-09-17"));
        assert_eq!(second["status"], "waiting");
        // A listed paper waits on no choice of event.
        assert_eq!(events["pending"], json!([]));

        // A bill in no event: its paper is in none, and nothing else moves.
        let mut events = json!({"events": [
            ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
               json!([claim("r_secondclaimaaaaaaaaa"),
                      {"document": "d_statementaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure"}]),
               json!([])),
        ]});
        let bills = json!({"bills": {"r_sourcebillaaaaaaaaaa": {"papers": ["d_statementaaaaaaaaaaa"]}}, "payments": []});
        into_events(&mut events, &bills, &index(), &BTreeSet::new());
        let second = &events["events"][0];
        assert_eq!(second["members"].as_array().unwrap().len(), 1, "{second}");
        assert_eq!(second["expected"], wanted("2024-09-17"));

        // A paper a household decision names stays where it is; a paper
        // folded into another as its copy moves with that member; a
        // cancelled bill is no bill; a payment of the day joins its event.
        let mut events = json!({"events": [
            ev("e_firstaaaaaaaaaaaaaaa", "2024-09-03", json!([claim("r_firstclaimaaaaaaaaaa")]), wanted("2024-09-03")),
            ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
               json!([claim("r_secondclaimaaaaaaaaa"),
                      {"document": "d_decidedaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "household", "confidence": "sure"},
                      {"document": "d_scanaaaaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure",
                       "copies": ["d_sourcecopyaaaaaaaaaa"]}]),
               json!([])),
            ev("e_thirdaaaaaaaaaaaaaaa", "2024-10-01", json!([claim("r_thirdclaimaaaaaaaaaa")]), wanted("2024-10-01")),
        ]});
        let bills = json!({
            "bills": {
                "r_sourcebillaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa",
                    "papers": ["d_decidedaaaaaaaaaaaaa", "d_sourcecopyaaaaaaaaaa"]},
                "r_cancelledaaaaaaaaaaa": {"event": "e_thirdaaaaaaaaaaaaaaa", "status": "cancelled"},
            },
            "payments": [{"record": "r_deskpayaaaaaaaaaaaaa", "applied": [{"event": "e_thirdaaaaaaaaaaaaaaa", "amount": "5.00", "by": "day"}]}],
        });
        let decided: BTreeSet<String> = ["d_decidedaaaaaaaaaaaaa".to_string()].into();
        into_events(&mut events, &bills, &index(), &decided);
        let ids = |ev: &Value| -> Vec<String> {
            ev["members"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| s(m, "record").or(s(m, "document")).unwrap().to_string())
                .collect()
        };
        let first = &events["events"][0];
        assert_eq!(
            ids(first),
            [
                "r_firstclaimaaaaaaaaaa",
                "d_scanaaaaaaaaaaaaaaaa",
                "r_sourcebillaaaaaaaaaa"
            ],
            "{first}"
        );
        assert_eq!(
            first["members"][1]["copies"],
            json!(["d_sourcecopyaaaaaaaaaa"])
        );
        let second = &events["events"][1];
        assert_eq!(
            ids(second),
            ["r_secondclaimaaaaaaaaa", "d_decidedaaaaaaaaaaaaa"],
            "{second}"
        );
        assert_eq!(second["members"][1]["rule"], "household");
        let third = &events["events"][2];
        assert_eq!(
            ids(third),
            [
                "r_thirdclaimaaaaaaaaaa",
                "r_cancelledaaaaaaaaaaa",
                "r_deskpayaaaaaaaaaaaaa"
            ],
            "{third}"
        );
        assert_eq!(third["members"][1]["cancelled"], true);
        assert_eq!(
            third["expected"],
            wanted("2024-10-01"),
            "a cancelled bill is no bill"
        );

        // A cancelled bill's paper its date put in the bill's event already
        // is cancelled too; a scan a decision placed keeps the source's copy
        // folded into it; a bill an older decision put elsewhere leaves.
        let mut events = json!({"events": [
            ev("e_firstaaaaaaaaaaaaaaa", "2024-09-03",
               json!([claim("r_firstclaimaaaaaaaaaa"),
                      {"document": "d_statementaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure"}]),
               json!([])),
            ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
               json!([claim("r_secondclaimaaaaaaaaa"),
                      {"document": "d_scanaaaaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "household", "confidence": "sure",
                       "copies": ["d_sourcecopyaaaaaaaaaa"]},
                      {"record": "r_livebillaaaaaaaaaaaa", "kind": "bill", "role": "bill", "rule": "household", "confidence": "sure"}]),
               json!([])),
            ev("e_thirdaaaaaaaaaaaaaaa", "2024-10-01", json!([claim("r_thirdclaimaaaaaaaaaa")]), wanted("2024-10-01")),
        ]});
        let bills = json!({
            "bills": {
                "r_cancelledaaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa", "status": "cancelled",
                    "papers": ["d_statementaaaaaaaaaaa"]},
                "r_livebillaaaaaaaaaaaa": {"event": "e_thirdaaaaaaaaaaaaaaa", "papers": ["d_sourcecopyaaaaaaaaaa"]},
            },
            "payments": [],
        });
        let decided: BTreeSet<String> = [
            "d_scanaaaaaaaaaaaaaaaa".to_string(),
            "r_secondclaimaaaaaaaaa".to_string(),
        ]
        .into();
        into_events(&mut events, &bills, &index(), &decided);
        let first = &events["events"][0];
        assert_eq!(first["members"][1]["cancelled"], true, "{first}");
        assert_eq!(first["expected"], wanted("2024-09-03"), "{first}");
        let second = &events["events"][1];
        assert_eq!(
            ids(second),
            ["r_secondclaimaaaaaaaaa", "d_scanaaaaaaaaaaaaaaaa"],
            "{second}"
        );
        assert_eq!(second["members"][1]["rule"], "household");
        let third = &events["events"][2];
        assert_eq!(
            ids(third),
            ["r_thirdclaimaaaaaaaaaa", "r_livebillaaaaaaaaaaaa"],
            "{third}"
        );
        assert!(third.get("expected").is_none(), "{third}");

        // A decided statement of a cancelled bill stays and is cancelled; a
        // paper a live and a cancelled bill both list is the live one's; a
        // payment an older decision put elsewhere leaves for where it paid.
        let mut events = json!({"events": [
            ev("e_firstaaaaaaaaaaaaaaa", "2024-09-03",
               json!([claim("r_firstclaimaaaaaaaaaa"),
                      {"document": "d_decidedaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "household", "confidence": "sure"},
                      {"record": "r_paymentaaaaaaaaaaaaa", "kind": "payment", "role": "payment", "rule": "household", "confidence": "sure"}]),
               json!([])),
            ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
               json!([claim("r_secondclaimaaaaaaaaa"),
                      {"document": "d_sharedaaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure"}]),
               json!([])),
            ev("e_thirdaaaaaaaaaaaaaaa", "2024-10-01", json!([claim("r_thirdclaimaaaaaaaaaa")]), wanted("2024-10-01")),
        ]});
        let bills = json!({
            "bills": {
                "r_acancelledaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "status": "cancelled",
                    "papers": ["d_decidedaaaaaaaaaaaaa", "d_sharedaaaaaaaaaaaaaa"]},
                "r_blivebillaaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "papers": ["d_sharedaaaaaaaaaaaaaa"]},
            },
            "payments": [{"record": "r_paymentaaaaaaaaaaaaa", "applied": [{"event": "e_thirdaaaaaaaaaaaaaaa", "amount": "5.00", "by": "day"}]}],
        });
        let decided: BTreeSet<String> = ["d_decidedaaaaaaaaaaaaa".to_string()].into();
        into_events(&mut events, &bills, &index(), &decided);
        let first = &events["events"][0];
        assert_eq!(
            ids(first),
            ["r_firstclaimaaaaaaaaaa", "d_decidedaaaaaaaaaaaaa"],
            "{first}"
        );
        assert_eq!(first["members"][1]["cancelled"], true, "{first}");
        let second = &events["events"][1];
        let shared = second["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| s(m, "document") == Some("d_sharedaaaaaaaaaaaaaa"))
            .unwrap();
        assert!(shared.get("cancelled").is_none(), "{second}");
        assert!(second.get("expected").is_none(), "{second}");
        let third = &events["events"][2];
        assert_eq!(
            ids(third),
            ["r_thirdclaimaaaaaaaaaa", "r_paymentaaaaaaaaaaaaa"],
            "{third}"
        );

        // Bills in different events that list one paper, or two copies of
        // one: a live bill places it before a cancelled one, one in an event
        // before one in none, and between equals the first by id.
        let shared = |bills: Value| {
            let mut events = json!({"events": [
                ev("e_firstaaaaaaaaaaaaaaa", "2024-09-03", json!([claim("r_firstclaimaaaaaaaaaa")]), wanted("2024-09-03")),
                ev("e_secondaaaaaaaaaaaaaa", "2024-09-17",
                   json!([claim("r_secondclaimaaaaaaaaa"),
                          {"document": "d_sharedaaaaaaaaaaaaaa", "kind": "bill", "role": "paper", "rule": "D2", "confidence": "sure",
                           "copies": ["d_reissueaaaaaaaaaaaaa"]}]),
                   json!([])),
            ]});
            into_events(
                &mut events,
                &json!({"bills": bills, "payments": []}),
                &index(),
                &BTreeSet::new(),
            );
            let at: Vec<(usize, Value)> = events["events"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .flat_map(|(i, ev)| {
                    ev["members"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|m| s(m, "document") == Some("d_sharedaaaaaaaaaaaaaa"))
                        .map(move |m| (i, m.clone()))
                        .collect::<Vec<_>>()
                })
                .collect();
            at
        };
        // A cancelled bill sorts first by id; the live one places the copy.
        let at = shared(json!({
            "r_acancelledaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "status": "cancelled", "papers": ["d_reissueaaaaaaaaaaaaa"]},
            "r_blivebillaaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa", "claim": "r_firstclaimaaaaaaaaaa", "papers": ["d_sharedaaaaaaaaaaaaaa"]},
        }));
        assert_eq!(at.len(), 1, "{at:?}");
        assert_eq!(at[0].0, 0, "{at:?}");
        assert!(at[0].1.get("cancelled").is_none(), "{at:?}");
        assert_eq!(at[0].1["confidence"], "sure");
        // A bill in no event sorts first; the one in an event places it.
        let at = shared(json!({
            "r_anoeventaaaaaaaaaaaa": {"papers": ["d_sharedaaaaaaaaaaaaaa"]},
            "r_bineventaaaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa", "papers": ["d_reissueaaaaaaaaaaaaa"]},
        }));
        assert_eq!((at.len(), at[0].0), (1, 0), "{at:?}");
        assert_eq!(at[0].1["confidence"], "likely");
        // Equals: the first by id, whatever order the rows come in.
        let at = shared(json!({
            "r_bsecondaaaaaaaaaaaaa": {"event": "e_firstaaaaaaaaaaaaaaa", "papers": ["d_sharedaaaaaaaaaaaaaa"]},
            "r_afirstaaaaaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "papers": ["d_sharedaaaaaaaaaaaaaa"]},
        }));
        assert_eq!((at.len(), at[0].0), (1, 1), "{at:?}");
        // Every bill listing it cancelled: it is cancelled.
        let at = shared(json!({
            "r_acancelledaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "status": "cancelled", "papers": ["d_sharedaaaaaaaaaaaaaa"]},
            "r_bcancelledaaaaaaaaaa": {"event": "e_secondaaaaaaaaaaaaaa", "status": "cancelled", "papers": ["d_reissueaaaaaaaaaaaaa"]},
        }));
        assert_eq!(at[0].1["cancelled"], true, "{at:?}");
    }

    use super::*;

    const EVENTS: &str = include_str!("../tests/fixtures/bills/events.json");
    const PAPERS: &str = include_str!("../tests/fixtures/bills/papers.json");

    /// The scenario's papers as filed documents.
    fn index() -> PersonIndex {
        index_of(serde_json::from_str(PAPERS).unwrap())
    }

    fn index_of(papers: Vec<Value>) -> PersonIndex {
        let mut idx = PersonIndex::new("p_test");
        for p in papers {
            let id = p["id"].as_str().unwrap();
            let mut d = json!({
                "id": id, "path": format!("Robin/Claims/2026/{id}.pdf"), "sha256": id, "md5": id,
                "size": 1, "media_type": "application/pdf", "doc_type": p["type"],
                "organization": p["org"], "date": p["date"], "statement": p["statement"],
                "filed_at": "2026-01-25T00:00:00Z",
                "origin": {"kind": "file", "action": "copied"},
                "provenance": {"source": {"kind": "scan"}, "method": "file",
                               "filed_at": "2026-01-25T00:00:00Z", "filed_by": "medrec 0.9.1"}
            });
            if let Some(s) = p.get("same_statement_as") {
                d["same_statement_as"] = s.clone();
            }
            idx.documents.push(serde_json::from_value(d).unwrap());
        }
        idx
    }

    fn person() -> Person {
        serde_json::from_value(json!({"id": "p_test", "name": "Robin Testperson",
            "folder": "Robin Testperson", "created_at": "2025-03-07T00:00:00Z"}))
        .unwrap()
    }

    fn bill<'a>(v: &'a Value, id: &str) -> &'a Value {
        v["bills"]
            .get(id)
            .unwrap_or_else(|| panic!("no bill {id}: {v}"))
    }

    fn row<'a>(v: &'a Value, list: &str, key: &str, id: &str) -> &'a Value {
        v[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r[key] == id)
            .unwrap_or_else(|| panic!("no {id} in {list}: {v}"))
    }

    const FROM_SOURCES: &str = include_str!("../tests/fixtures/bills/from_sources.json");

    /// A source's own bills and payments (`bill` and `payment` records), by
    /// the rules of docs/data-contract.md "Bills and payments from a source".
    #[test]
    fn a_sources_bills_and_payments_meet_claims_by_their_amounts() {
        let f: Value = serde_json::from_str(FROM_SOURCES).unwrap();
        let mut idx = index_of(serde_json::from_value(f["papers"].clone()).unwrap());
        idx.records = serde_json::from_value(f["records"].clone()).unwrap();
        // Marked on the statement before the source gave the bill.
        let marked = Payment {
            id: "o_markedaaaaaaaaaaaaaa".into(),
            document: "d_bonestatementaaaaaaa".into(),
            on: "2024-03-19".into(),
            amount: Amount {
                amount: "40.00".into(),
                currency: "USD".into(),
            },
            at: "2024-03-19T12:00:00Z".into(),
            by: None,
            request: None,
        };
        let v = build(
            &person(),
            &idx,
            &PersonText::new("p_test"),
            &f["events"],
            &[marked],
        );
        assert_eq!(
            v["marked_on_source"][0]["bill"], "r_bonebillaaaaaaaaaaaa",
            "{v}"
        );
        assert!(not_applied(&v).contains("o_markedaaaaaaaaaaaaaa"));

        // The statement the bill names is its paper, not a bill of its own.
        assert!(v["bills"].get("d_bonestatementaaaaaaa").is_none(), "{v}");
        let bone = bill(&v, "r_bonebillaaaaaaaaaaaa");
        assert_eq!(bone["papers"], json!(["d_bonestatementaaaaaaa"]));
        assert_eq!(bone["claim"], "r_boneclaimaaaaaaaaaaa");
        assert_eq!(bone["account"], "0000001");
        assert_eq!(bone["lines"][0]["code"]["text"], "Synthetic bone visit");
        // Paid by the one payment of its organization that equals it.
        assert_eq!(bone["paid"][0]["record"], "r_bonepayaaaaaaaaaaaaa");
        assert_eq!(
            (&bone["paid_total"], &bone["left"], &bone["settled"]),
            (&json!("40.00"), &json!("0.00"), &json!(true))
        );

        let nb = |c: &str| {
            v["not_billed"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["claims"].as_array().unwrap().iter().any(|x| x == c))
                .cloned()
        };
        // A detail meets its visit's claim by its amount; less leaves the
        // rest owed, with where the part was paid.
        assert_eq!(nb("r_boneclaimaaaaaaaaaaa"), None);
        assert_eq!(nb("r_talkclaimoneaaaaaaaa"), None);
        let two = nb("r_talkclaimtwoaaaaaaaa").expect("the rest is still owed");
        assert_eq!(
            (&two["you_owe"], &two["paid_total"]),
            (&json!("10.00"), &json!("20.00"))
        );
        assert_eq!(
            two["paid_from"],
            json!([{"from": "payment", "record": "r_talkpayaaaaaaaaaaaaa"}])
        );
        // A desk payment of the only visit there that day.
        assert_eq!(nb("r_deskclaimaaaaaaaaaaa"), None);

        // A subscription is self-paid, meets no claim, and a claim of its
        // period with a share is worth a call.
        assert_eq!(
            v["self_paid"],
            json!([{"payment": "r_subpayaaaaaaaaaaaaaa", "provider": "Sample Chat Care",
                    "period": {"start": "2024-06-01", "end": "2024-06-30"},
                    "amount": "60.00", "currency": "USD"}])
        );
        assert!(nb("r_subclaimaaaaaaaaaaaa").is_some());
        let call = row(&v, "worth_a_call", "reason", "subscription_and_share");
        assert_eq!(call["claim"], "r_subclaimaaaaaaaaaaaa");

        // A refund and the charge it refunds pay nothing.
        for id in ["r_chargeaaaaaaaaaaaaaa", "r_refundaaaaaaaaaaaaaa"] {
            let p = row(&v, "payments", "record", id);
            assert_eq!(p["refunded"], true);
            assert!(p.get("applied").is_none());
        }
        let talk = row(&v, "payments", "record", "r_talkpayaaaaaaaaaaaaa");
        assert_eq!(talk["applied"].as_array().unwrap().len(), 2);
        // Each says how it was matched.
        let by = |id: &str| {
            row(&v, "payments", "record", id)["applied"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["by"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(by("r_bonepayaaaaaaaaaaaaa"), ["equal"]);
        assert_eq!(by("r_talkpayaaaaaaaaaaaaa"), ["detail", "detail"]);
        assert_eq!(by("r_deskpayaaaaaaaaaaaaa"), ["day"]);
        assert_eq!(by("r_eyepayaaaaaaaaaaaaaa"), ["detail"]);

        // A bill part paid owes the rest of its share: what it asks in all is
        // what it owes and what was paid on it, so it asks no less.
        let eye = bill(&v, "r_eyebillaaaaaaaaaaaaa");
        assert_eq!(
            (
                &eye["amount_due"],
                &eye["paid_total"],
                &eye["claim_you_owe"]
            ),
            (&json!("10.00"), &json!("20.00"), &json!("30.00")),
            "{eye}"
        );
        let calls = v["worth_a_call"].as_array().unwrap();
        assert!(
            !calls.iter().any(|c| c["bill"] == "r_eyebillaaaaaaaaaaaaa"),
            "{v}"
        );

        // A card charge of the desk payment's amount, at its shop, two days
        // after: the same payment, which the source's record already paid.
        let card = |tx: &str, day: &str, amount: &str| crate::cards::Charge {
            transaction: tx.into(),
            merchant: "Example Foot Office".into(),
            date: day.into(),
            amount: Amount {
                amount: amount.into(),
                currency: "USD".into(),
            },
            card_last4: None,
            pending: false,
            other_person: false,
        };
        let w = build_with(
            &person(),
            &idx,
            &PersonText::new("p_test"),
            &f["events"],
            &[],
            &[
                card("tx-desk", "2024-05-16", "25.00"),
                // A second charge of that amount is not the same payment
                // again, and the claim the desk payment met is not its.
                card("tx-desk-again", "2024-05-17", "25.00"),
                // The amount of a payment the source refunded: not it.
                card("tx-after-refund", "2024-07-02", "15.00"),
            ],
            &[],
        );
        let row = |tx: &str| {
            w["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["evidence"]["transaction"] == tx)
                .unwrap()
                .clone()
        };
        let desk = row("tx-desk");
        assert_eq!(desk["same_as"], "r_deskpayaaaaaaaaaaaaa", "{desk}");
        assert!(desk.get("applied").is_none(), "{desk}");
        let again = row("tx-desk-again");
        assert!(again.get("same_as").is_none(), "{again}");
        assert!(again.get("applied").is_none(), "{again}");
        assert!(row("tx-after-refund").get("same_as").is_none());
        // Private with the payment it is the same as.
        let ties = record_ties(&w);
        assert!(ties
            .iter()
            .any(|(of, id)| of == "r_deskpayaaaaaaaaaaaaa" && *id == desk["card"]));
    }

    /// A part payment of a visit with a claim of no share still counts
    /// toward the share; a subscription priced by an item that names no
    /// visit is still self-paid.
    #[test]
    fn a_part_payment_counts_beside_a_claim_of_no_share() {
        let f: Value = serde_json::from_str(FROM_SOURCES).unwrap();
        let mut idx = index_of(Vec::new());
        let prov = f["records"][0]["provenance"].clone();
        let rec = |id: &str, kind: &str, date: &str, fields: Value| {
            serde_json::from_value::<Record>(json!({"id": id, "kind": kind, "key": id,
                "date": date, "display": kind, "fields": fields, "provenance": prov}))
            .unwrap()
        };
        let usd = |a: &str| json!({"amount": a, "currency": "USD"});
        idx.records = vec![
            rec(
                "r_zeroclaimaaaaaaaaaaa",
                "claim",
                "2024-08-06",
                json!({"visit": "r_zerovisitaaaaaaaaaaa"}),
            ),
            rec(
                "r_shareclaimaaaaaaaaaa",
                "claim",
                "2024-08-06",
                json!({"visit": "r_zerovisitaaaaaaaaaaa"}),
            ),
            rec(
                "r_zeropayaaaaaaaaaaaaa",
                "payment",
                "2024-08-20",
                json!({
                "amount": usd("5.00"), "provider": "Example Ear Clinic",
                "detail": [{"visit": "r_zerovisitaaaaaaaaaaa", "amount": usd("5.00")}]}),
            ),
            rec(
                "r_pricedsubaaaaaaaaaaa",
                "payment",
                "2024-08-01",
                json!({
                "amount": usd("60.00"), "provider": "Example Ear Clinic",
                "period": {"start": "2024-08-01", "end": "2024-08-31"},
                "detail": [{"amount": usd("60.00")}]}),
            ),
        ];
        let claim = |id: &str, owe: &str| {
            json!({"record": id, "kind": "claim", "role": "office",
            "rule": "C1", "provider": "Example Ear Clinic", "you_owe": owe})
        };
        let events = json!({"schema": "events/v1", "person": "p_test", "events": [
            {"id": "e_zeroaaaaaaaaaaaaaaaa", "kind": "outpatient", "start": "2024-08-06",
             "end": "2024-08-06", "place": "Example Ear Clinic",
             "money": {"currency": "USD", "you_owe": "20.00"},
             "members": [claim("r_zeroclaimaaaaaaaaaaa", "0.00"), claim("r_shareclaimaaaaaaaaaa", "20.00")]}
        ], "pending": [], "aliases": {}});
        let v = build(&person(), &idx, &PersonText::new("p_test"), &events, &[]);
        let rows = v["not_billed"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{v}");
        assert_eq!(
            (&rows[0]["you_owe"], &rows[0]["paid_total"]),
            (&json!("15.00"), &json!("5.00"))
        );
        assert_eq!(
            v["self_paid"][0]["payment"], "r_pricedsubaaaaaaaaaaa",
            "{v}"
        );
        let call = row(&v, "worth_a_call", "reason", "subscription_and_share");
        assert_eq!(call["claim"], "r_shareclaimaaaaaaaaaa");
    }

    /// What a source's bill asks in all is its patient's share where it
    /// gives one in its currency, else what it owes and what was paid on it
    /// by the source's word or by payments that name it; not one put on it
    /// for equalling what it owes.
    #[test]
    fn a_sources_bill_is_compared_by_what_it_asks_in_all() {
        let f: Value = serde_json::from_str(FROM_SOURCES).unwrap();
        let prov = f["records"][0]["provenance"].clone();
        let rec = |id: &str, kind: &str, date: &str, fields: Value| {
            serde_json::from_value::<Record>(json!({"id": id, "kind": kind, "key": id,
                "date": date, "display": kind, "status": "issued", "fields": fields,
                "provenance": prov}))
            .unwrap()
        };
        let money = |a: &str, c: &str| json!({"amount": a, "currency": c});
        let usd = |a: &str| money(a, "USD");
        let events = json!({"schema": "events/v1", "person": "p_test", "events": [
            {"id": "e_noseaaaaaaaaaaaaaaaa", "kind": "outpatient", "start": "2024-09-10",
             "end": "2024-09-10", "place": "Example Nose Clinic",
             "money": {"currency": "USD", "you_owe": "30.00"},
             "members": [{"record": "r_noseclaimaaaaaaaaaaa", "kind": "claim", "role": "office",
                          "rule": "C1", "provider": "Example Nose Clinic", "you_owe": "30.00"}]}
        ], "pending": [], "aliases": {}});
        // Each case: the bill's own fields beside `owed`, and payments.
        let case = |bill: Value, pays: Vec<Value>| -> Option<Value> {
            let mut fields = json!({"when": "2024-09-10", "provider": "Example Nose Clinic",
                "service_period": {"start": "2024-09-10", "end": "2024-09-10"}});
            for (k, v) in bill.as_object().unwrap() {
                fields[k] = v.clone();
            }
            let mut idx = index_of(Vec::new());
            idx.records = vec![
                rec("r_noseclaimaaaaaaaaaaa", "claim", "2024-09-10", json!({})),
                rec("r_nosebillaaaaaaaaaaaa", "bill", "2024-09-10", fields),
            ];
            for (i, p) in pays.into_iter().enumerate() {
                let id = format!("r_nosepay{}aaaaaaaaaaaa", (b'a' + i as u8) as char);
                idx.records.push(rec(&id, "payment", "2024-09-20", p));
            }
            let v = build(&person(), &idx, &PersonText::new("p_test"), &events, &[]);
            let calls = v["worth_a_call"].as_array().unwrap();
            calls
                .iter()
                .find(|c| c["bill"] == "r_nosebillaaaaaaaaaaaa")
                .cloned()
        };
        let named = |a: &str| {
            json!({"amount": usd(a), "provider": "Example Nose Clinic",
            "detail": [{"bill": "r_nosebillaaaaaaaaaaaa", "amount": usd(a)}]})
        };

        // Its patient's share is what it asks, whatever was paid.
        let call = case(
            json!({"owed": usd("10.00"), "patient_responsibility": usd("50.00")}),
            vec![named("20.00")],
        )
        .expect("asks more than the share");
        assert_eq!(
            (
                &call["reason"],
                &call["asked"],
                &call["asked_in_all"],
                &call["owed"]
            ),
            (
                &json!("asks_more"),
                &json!("10.00"),
                &json!("50.00"),
                &json!("30.00")
            )
        );
        // Its own word of what was paid comes before the payments named.
        assert_eq!(
            case(
                json!({"owed": usd("10.00"), "patient_paid": usd("20.00")}),
                vec![named("5.00")]
            ),
            None
        );
        // A share in another currency is not its figure.
        assert_eq!(
            case(
                json!({"owed": usd("10.00"), "patient_responsibility": money("50.00", "EUR")}),
                vec![named("20.00")]
            ),
            None
        );
        // A payment put on it for equalling what it owes is not added back.
        let equal = json!({"amount": usd("30.00"), "provider": "Example Nose Clinic"});
        assert_eq!(case(json!({"owed": usd("30.00")}), vec![equal]), None);
    }

    #[test]
    fn each_bill_has_its_claim_what_was_paid_and_what_is_left() {
        let events: Value = serde_json::from_str(EVENTS).unwrap();
        let paid = Payment {
            id: "o_paidaaaaaaaaaaaaaaaa".into(),
            document: "d_readerbillaaaaaaaaaa".into(),
            on: "2024-11-12".into(),
            amount: Amount {
                amount: "12.00".into(),
                currency: "USD".into(),
            },
            at: "2024-11-12T12:00:00Z".into(),
            by: None,
            request: None,
        };
        // A payment marked in another currency is listed and not counted.
        let euros = Payment {
            id: "o_euroaaaaaaaaaaaaaaaa".into(),
            on: "2024-11-13".into(),
            amount: Amount {
                amount: "7.00".into(),
                currency: "EUR".into(),
            },
            ..paid.clone()
        };
        let v = build(
            &person(),
            &index(),
            &PersonText::new("p_test"),
            &events,
            &[paid, euros],
        );
        assert_eq!(v["schema"], SCHEMA);
        let order: Vec<&str> = v["bills"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            order,
            [
                "d_readerbillaaaaaaaaaa",
                "d_visionlateraaaaaaaaa",
                "d_scanbillaaaaaaaaaaaa",
                "d_visionbillaaaaaaaaaa",
                "d_allergybillaaaaaaaaa"
            ],
            "keyed by document, newest first, a copy only under its first"
        );
        assert_eq!(
            v["copy_of"],
            json!({"d_scancopyoneaaaaaaaaa": "d_scanbillaaaaaaaaaaaa",
                "d_scancopytwoaaaaaaaaa": "d_scanbillaaaaaaaaaaaa"})
        );

        // A statement whose claim D3s matched, paid by two receipts.
        let scan = bill(&v, "d_scanbillaaaaaaaaaaaa");
        assert_eq!(
            scan["copies"],
            json!(["d_scancopyoneaaaaaaaaa", "d_scancopytwoaaaaaaaaa"])
        );
        assert_eq!(
            (&scan["event"], &scan["rule"]),
            (&json!("e_scanaaaaaaaaaaaaaaaa"), &json!("D3s"))
        );
        assert_eq!(scan["claim"], "r_scanroomaaaaaaaaaaaa");
        assert_eq!(scan["phone"], "555-010-0155");
        let by: Vec<&str> = scan["paid"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["document"].as_str().unwrap())
            .collect();
        assert_eq!(by, ["d_scanpaidoneaaaaaaaaa", "d_scanpaidtwoaaaaaaaaa"]);
        assert_eq!(
            (&scan["paid_total"], &scan["left"], &scan["settled"]),
            (&json!("90.00"), &json!("0.00"), &json!(true))
        );

        // One that asks more than its claim's share, part of it marked paid.
        let reader = bill(&v, "d_readerbillaaaaaaaaaa");
        assert_eq!(
            reader["claim"], "r_scanreaderaaaaaaaaaa",
            "the event's claim from its biller"
        );
        assert_eq!(reader["paid"][0]["from"], "household");
        assert!(reader["paid"][0].get("counted").is_none());
        assert_eq!(
            (
                &reader["paid"][1]["currency"],
                &reader["paid"][1]["counted"]
            ),
            (&json!("EUR"), &json!(false))
        );
        assert_eq!(
            (&reader["paid_total"], &reader["left"], &reader["settled"]),
            (&json!("12.00"), &json!("18.00"), &json!(false))
        );

        // A first statement, and the later one from its biller.
        let vision = bill(&v, "d_visionbillaaaaaaaaaa");
        assert_eq!(vision["superseded_by"], "d_visionlateraaaaaaaaa");
        assert!(bill(&v, "d_visionlateraaaaaaaaa")
            .get("superseded_by")
            .is_none());

        // Worth a call, in the bills' order, then the desk payments.
        let calls: Vec<(&str, &str)> = v["worth_a_call"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["reason"].as_str().unwrap(), c["bill"].as_str().unwrap()))
            .collect();
        assert_eq!(
            calls,
            [
                ("asks_more", "d_readerbillaaaaaaaaaa"),
                ("asks_less", "d_visionbillaaaaaaaaaa"),
                ("no_claim", "d_allergybillaaaaaaaaa"),
                ("desk_copay", "d_deskaaaaaaaaaaaaaaaa"),
            ],
            "a later statement repeating a balance is no missing claim"
        );
        let desk = row(&v, "worth_a_call", "reason", "desk_copay");
        assert_eq!(
            (&desk["asked"], &desk["owed"], &desk["claim"]),
            (
                &json!("25.00"),
                &json!("10.00"),
                &json!("r_rehabaaaaaaaaaaaaaaa")
            )
        );
        let more = row(&v, "worth_a_call", "reason", "asks_more");
        assert_eq!(
            (&more["asked"], &more["owed"]),
            (&json!("30.00"), &json!("22.00"))
        );

        // Receipts: to a bill, to a visit, or to neither.
        assert_eq!(
            row(&v, "receipts", "document", "d_scanpaidtwoaaaaaaaaa")["bill"],
            "d_scanbillaaaaaaaaaaaa"
        );
        assert_eq!(
            row(&v, "receipts", "document", "d_deskaaaaaaaaaaaaaaaa")["event"],
            "e_rehabaaaaaaaaaaaaaaa"
        );
        let stray = row(&v, "receipts", "document", "d_strayaaaaaaaaaaaaaaa");
        assert!(
            stray.get("bill").is_none() && stray.get("event").is_none(),
            "{stray}"
        );

        // Not billed yet: the shares nothing has met, summed by provider, a
        // fill marked.
        let nb: Vec<(&str, &str, Option<bool>)> = v["not_billed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["event"].as_str().unwrap(),
                    n["you_owe"].as_str().unwrap(),
                    n["fill"].as_bool(),
                )
            })
            .collect();
        assert_eq!(
            nb,
            [
                ("e_fillaaaaaaaaaaaaaaaa", "7.50", Some(true)),
                ("e_fillingaaaaaaaaaaaaa", "31.00", None),
            ]
        );
    }

    fn reasons(v: &Value) -> Vec<(&str, &str)> {
        v["worth_a_call"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["bill"].as_str().unwrap(), c["reason"].as_str().unwrap()))
            .collect()
    }

    /// A bill no insurer is billed for has no claim, and isn't asked for one.
    #[test]
    fn a_self_pay_bill_is_not_missing_a_claim() {
        let events: Value = serde_json::from_str(EVENTS).unwrap();
        let (alone, claimed) = ("d_allergybillaaaaaaaaa", "d_readerbillaaaaaaaaaa");
        let says = |id: &str, text: &str| {
            let mut texts = PersonText::new("p_test");
            texts.texts.insert(id.into(), text.into());
            build(&person(), &index(), &texts, &events, &[])
        };
        for (text, kind) in [
            ("Sample storage fee\nAmount due $75.00", Some("storage")),
            ("Specimen\n  storage, 12 months", Some("storage")),
            ("Yearly tissue\nbank storage", Some("storage")),
            ("Insurance: Self-pay", Some("stated")),
            ("Financial class SELF PAY", Some("stated")),
            ("Self-pay account", Some("stated")),
            // What any bill may say, and what its other pages do.
            ("If you self pay, ask about our discounts", None),
            ("Office visit\n\u{c}Storage fee", None),
            ("Skin test", None),
        ] {
            let v = says(alone, text);
            assert_eq!(bill(&v, alone)["self_pay"].as_str(), kind, "{text}");
            let asked = reasons(&v).contains(&(alone, "no_claim"));
            assert_eq!(asked, kind.is_none(), "{text}");
        }
        // One with a claim was billed to an insurer, whatever it says.
        let v = says(claimed, "Insurance: Self-pay");
        assert!(bill(&v, claimed).get("self_pay").is_none());
        assert!(reasons(&v).contains(&(claimed, "asks_more")));
    }

    #[test]
    fn a_settled_bill_is_not_worth_a_call() {
        let events: Value = serde_json::from_str(EVENTS).unwrap();
        let no_text = PersonText::new("p_test");
        for (id, amount) in [
            ("d_allergybillaaaaaaaaa", "75.00"),
            ("d_readerbillaaaaaaaaaa", "30.00"),
            ("d_visionbillaaaaaaaaaa", "9.00"),
        ] {
            let paid = |amount: &str| {
                let p = Payment {
                    id: "o_paidaaaaaaaaaaaaaaaa".into(),
                    document: id.into(),
                    on: "2025-01-14".into(),
                    amount: Amount {
                        amount: amount.into(),
                        currency: "USD".into(),
                    },
                    at: "2025-01-14T10:00:00Z".into(),
                    by: None,
                    request: None,
                };
                build(&person(), &index(), &no_text, &events, &[p])
            };
            let part = paid("1.00");
            assert!(reasons(&part).iter().any(|(b, _)| *b == id), "{id}");
            let full = paid(amount);
            assert_eq!(bill(&full, id)["settled"], true);
            assert!(!reasons(&full).iter().any(|(b, _)| *b == id), "{id}");
        }
    }

    /// The scenario's papers, of which these are entered in error.
    fn index_without(gone: &[&str]) -> PersonIndex {
        let mut idx = index();
        for d in &mut idx.documents {
            if gone.contains(&d.id.as_str()) {
                says(d, &["entered-in-error"]);
            }
        }
        idx
    }

    /// What each of a paper's sources says of it.
    fn says(d: &mut Document, statuses: &[&str]) {
        let raw = |i: usize| format!("Records/example-{i}/Binary/{}.json", d.id);
        let words: Vec<Value> = statuses
            .iter()
            .enumerate()
            .map(|(i, s)| json!({"raw_path": raw(i), "status": s}))
            .collect();
        d.words = serde_json::from_value(json!(words)).unwrap();
        d.provenance.raw_path = Some(raw(0));
        for i in 1..statuses.len() {
            let mut p = d.provenance.clone();
            p.raw_path = Some(raw(i));
            d.also_from.push(p);
        }
    }

    /// The scenario's events as they are made without these: a statement is
    /// its next copy's, and an event with no member is none.
    fn events_without(gone: &[&str]) -> Value {
        let mut v: Value = serde_json::from_str(EVENTS).unwrap();
        let stands = |id: &Value| !gone.contains(&id.as_str().unwrap());
        let evs = v["events"].as_array_mut().unwrap();
        for e in evs.iter_mut() {
            e["members"].as_array_mut().unwrap().retain_mut(|m| {
                let copies = m["copies"].as_array().cloned().unwrap_or_default();
                let mut left: Vec<Value> = copies.into_iter().filter(|c| stands(c)).collect();
                if m["document"].is_string() && !stands(&m["document"]) {
                    if left.is_empty() {
                        return false;
                    }
                    m["document"] = left.remove(0);
                }
                if m["copies"].is_array() {
                    m["copies"] = json!(left);
                }
                !m["record"].is_string() || stands(&m["record"])
            });
        }
        evs.retain(|e| !e["members"].as_array().unwrap().is_empty());
        v
    }

    fn payment(id: &str, document: &str, amount: &str) -> Payment {
        Payment {
            id: id.into(),
            document: document.into(),
            on: "2024-11-12".into(),
            amount: Amount {
                amount: amount.into(),
                currency: "USD".into(),
            },
            at: "2024-11-12T10:00:00Z".into(),
            by: None,
            request: None,
        }
    }

    fn built(idx: &PersonIndex, events: &Value, payments: &[Payment]) -> Value {
        build(&person(), idx, &PersonText::new("p_test"), events, payments)
    }

    const PAID_SHARE: &str = include_str!("../tests/fixtures/bills/paid-share.json");

    /// The bills of the paid-share scenario, with these payments marked.
    fn paid_share(payments: &[(&str, &str)]) -> Value {
        paid_share_with(payments, |_| {})
    }

    /// The same, with the scenario changed first.
    fn paid_share_with(payments: &[(&str, &str)], change: impl FnOnce(&mut Value)) -> Value {
        let mut v: Value = serde_json::from_str(PAID_SHARE).unwrap();
        change(&mut v);
        let idx = index_of(serde_json::from_value(v["papers"].clone()).unwrap());
        let marked: Vec<Payment> = payments
            .iter()
            .enumerate()
            .map(|(i, (doc, amount))| payment(&format!("o_share{i}aaaaaaaaaaaaaaa"), doc, amount))
            .collect();
        built(&idx, &v["events"], &marked)
    }

    /// Of an event's several claims, a bill takes the one whose share its
    /// payment equals; with no payment it takes none of them.
    #[test]
    fn a_payment_picks_the_claim_whose_share_it_equals() {
        let bill_id = "d_twoclaimbillaaaaaaaa";
        let none = paid_share(&[]);
        assert_eq!(bill(&none, bill_id).get("claim"), None, "{none}");
        let paid = paid_share(&[(bill_id, "45.00")]);
        let b = bill(&paid, bill_id);
        assert_eq!(b["claim"], "r_officetwoaaaaaaaaaaa", "{b}");
        assert_eq!(b["claim_you_owe"], "45.00");
        assert_eq!(b["settled"], true, "settled against an inferred amount due");
        assert_eq!(b["amount_due_from"], "only_amount");
        let other = bill(&paid, "d_dayonlybillaaaaaaaaa");
        assert_eq!(other.get("amount_due_from"), None, "a labelled amount due");
        assert_eq!(b.get("conflict"), None);
        // A payment equal to neither share picks neither.
        let other = paid_share(&[(bill_id, "12.00")]);
        assert_eq!(bill(&other, bill_id).get("claim"), None);
    }

    /// A bill D3 joined to its day's only visit, paid the share of another
    /// event's claim, says the two disagree and keeps its event.
    #[test]
    fn a_date_only_match_against_another_claims_share_is_a_conflict() {
        let bill_id = "d_dayonlybillaaaaaaaaa";
        let paid = paid_share(&[(bill_id, "60.00")]);
        let b = bill(&paid, bill_id);
        assert_eq!(b["event"], "e_dayonlyaaaaaaaaaaaaa", "{b}");
        assert_eq!(
            b["conflict"],
            json!({"reason": "paid_equals_another_claim",
                   "claim": "r_earlierclaimaaaaaaaa", "event": "e_earliervisitaaaaaaaa"})
        );
        // Paid its own visit's share, or nothing: no conflict.
        for payments in [vec![(bill_id, "20.00")], vec![]] {
            let v = paid_share(&payments);
            assert_eq!(bill(&v, bill_id).get("conflict"), None, "{v}");
        }
    }

    /// An event's member, by its record or document id.
    fn member<'a>(v: &'a mut Value, event: usize, id: &str) -> &'a mut Value {
        v["events"]["events"][event]["members"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|m| m["record"] == id || m["document"] == id)
            .unwrap()
    }

    /// The paid-equal claim comes before the claim from the bill's
    /// organization, and D3s's match by amount before both.
    #[test]
    fn the_paid_equal_claim_comes_after_d3s_and_before_the_organizations() {
        let bill_id = "d_twoclaimbillaaaaaaaa";
        let from_org = |v: &mut Value| {
            v["papers"][0]["org"] = json!("Sample Office Group");
            member(v, 0, "r_officetwoaaaaaaaaaaa")["provider"] = json!("Example Reading Group");
        };
        let none = paid_share_with(&[], from_org);
        assert_eq!(
            bill(&none, bill_id)["claim"],
            "r_officeoneaaaaaaaaaaa",
            "the organization's"
        );
        let paid = paid_share_with(&[(bill_id, "45.00")], from_org);
        assert_eq!(
            bill(&paid, bill_id)["claim"],
            "r_officetwoaaaaaaaaaaa",
            "the paid-equal"
        );
        let matched = paid_share_with(&[(bill_id, "45.00")], |v| {
            from_org(v);
            let m = member(v, 0, bill_id);
            m["rule"] = json!("D3s");
            m["matches"] = json!("r_officeoneaaaaaaaaaaa");
        });
        assert_eq!(
            bill(&matched, bill_id)["claim"],
            "r_officeoneaaaaaaaaaaa",
            "D3s's"
        );
    }

    /// No conflict for a bill placed by another rule or a sure D3, for an
    /// event outside the 183 days up to the bill, or when two other claims
    /// share the amount paid.
    #[test]
    fn a_conflict_needs_a_date_only_d3_and_exactly_one_claim_in_the_window() {
        let bill_id = "d_dayonlybillaaaaaaaaa";
        let paid = [(bill_id, "60.00")];
        let no_conflict = |why: &str, change: &dyn Fn(&mut Value)| {
            let v = paid_share_with(&paid, change);
            assert_eq!(bill(&v, bill_id).get("conflict"), None, "{why}: {v}");
        };
        no_conflict("D2", &|v| member(v, 1, bill_id)["rule"] = json!("D2"));
        // Paid the visit's whole share, of two claims none of which is it.
        no_conflict("the visit's whole share", &|v| {
            let ev = &mut v["events"]["events"][1];
            ev["money"]["you_owe"] = json!("60.00");
            let mut second = ev["members"][0].clone();
            second["record"] = json!("r_dayonlysecondaaaaaaa");
            second["you_owe"] = json!("40.00");
            ev["members"].as_array_mut().unwrap().insert(1, second);
        });
        no_conflict("a sure D3", &|v| {
            member(v, 1, bill_id)["confidence"] = json!("sure")
        });
        // 185 days before 2024-11-05.
        no_conflict("too early", &|v| {
            v["events"]["events"][2]["start"] = json!("2024-05-04");
            v["events"]["events"][2]["end"] = json!("2024-05-04");
        });
        no_conflict("after the bill", &|v| {
            v["events"]["events"][2]["start"] = json!("2024-11-20");
            v["events"]["events"][2]["end"] = json!("2024-11-20");
        });
        no_conflict("two claims", &|v| {
            let mut twin = v["events"]["events"][2].clone();
            twin["id"] = json!("e_earliertwinaaaaaaaaa");
            twin["members"][0]["record"] = json!("r_earliertwinaaaaaaaaa");
            v["events"]["events"].as_array_mut().unwrap().push(twin);
        });
        // The window's first day is in it.
        let edge = paid_share_with(&paid, |v| {
            v["events"]["events"][2]["start"] = json!("2024-05-06");
            v["events"]["events"][2]["end"] = json!("2024-05-06");
        });
        assert_eq!(
            bill(&edge, bill_id)["conflict"]["claim"],
            "r_earlierclaimaaaaaaaa"
        );
    }

    const SCAN: [&str; 3] = [
        "d_scanbillaaaaaaaaaaaa",
        "d_scancopyoneaaaaaaaaa",
        "d_scancopytwoaaaaaaaaa",
    ];

    fn all(_: &str) -> bool {
        true
    }

    /// A statement whose first paper is entered in error is its next copy's,
    /// with every payment.
    #[test]
    fn a_statement_is_its_next_copys_while_its_first_paper_is_in_error() {
        let [first, next, last] = SCAN;
        let marked = [payment("o_paidaaaaaaaaaaaaaaaa", first, "3.00")];
        let before = built(&index(), &events_without(&[]), &marked);
        let gone = [first];
        let v = built(&index_without(&gone), &events_without(&gone), &marked);
        assert!(v["bills"].get(first).is_none());
        let b = bill(&v, next);
        assert_eq!(b["copies"], json!([last]));
        assert_eq!(b["in_error"], json!([first]));
        for k in ["paid", "paid_total", "left", "settled", "event", "claim"] {
            assert_eq!(b[k], bill(&before, first)[k], "{k}");
        }
        assert_eq!(b["paid_total"], "93.00");
        assert_eq!(v["copy_of"], json!({last: next}));
        assert_eq!(v["in_error"], json!({first: {"as": "copy", "bill": next}}));
        assert_eq!(in_error(&v, &all), None);
        // It is as it was once it comes back.
        assert_eq!(built(&index(), &events_without(&[]), &marked), before);
        assert!(before.get("in_error").is_none());
    }

    /// One every paper of which is entered in error is in no total and worth
    /// no call, settles no bill, and what paid it pays nothing else.
    #[test]
    fn a_bill_in_error_is_in_no_total_and_what_paid_it_pays_no_other() {
        let [first, next, last] = SCAN;
        let mark = payment("o_paidaaaaaaaaaaaaaaaa", last, "3.00");
        let v = built(
            &index_without(&SCAN),
            &events_without(&SCAN),
            std::slice::from_ref(&mark),
        );
        assert!(SCAN.iter().all(|id| v["bills"].get(id).is_none()));
        assert!(!reasons(&v).iter().any(|(b, _)| SCAN.contains(b)));
        let paid = bill(&built(&index(), &events_without(&[]), &[mark]), first)["paid"].clone();
        assert_eq!(paid.as_array().unwrap().len(), 3);
        assert_eq!(
            v["in_error"],
            json!({
                first: {"as": "bill", "not_applied": paid},
                next: {"as": "copy", "bill": first},
                last: {"as": "copy", "bill": first},
            })
        );
        for id in ["d_scanpaidoneaaaaaaaaa", "d_scanpaidtwoaaaaaaaaa"] {
            let r = row(&v, "receipts", "document", id);
            assert_eq!(r["bill_in_error"], first);
            assert!(r.get("bill").is_none() && r.get("event").is_none(), "{r}");
        }
        // Nothing has asked for its claim's share.
        let nb = row(&v, "not_billed", "provider", "Sample Imaging House");
        assert_eq!(nb["you_owe"], "90.00");
        // Another bill of that biller's is not paid by them, but for one that
        // is a receipt's amount to the cent.
        for (due, bill_of) in [("41.00", None), ("50.00", Some("d_scanpaidoneaaaaaaaaa"))] {
            let mut idx = index_without(&SCAN);
            let mut other = index().documents[0].clone();
            other.id = "d_scanotheraaaaaaaaaaa".into();
            let st = other.statement.as_mut().unwrap();
            st.amount_due.as_mut().unwrap().amount = due.into();
            st.statement_date = Some("2024-10-15".into());
            idx.documents.push(other);
            let v = built(&idx, &events_without(&SCAN), &[]);
            let b = bill(&v, "d_scanotheraaaaaaaaaaa");
            let paid = b["paid"].as_array().unwrap();
            let by: Vec<Option<&str>> = paid.iter().map(|p| p["document"].as_str()).collect();
            assert_eq!(by, Vec::from_iter(bill_of.map(Some)), "{due}");
            assert_eq!(b["settled"], bill_of.is_some());
        }
    }

    /// A payment the household marked on one is said by the page that loses
    /// it, and one it may not show is not.
    #[test]
    fn a_payment_marked_on_a_bill_in_error_is_said() {
        let (paid, unpaid) = ("d_readerbillaaaaaaaaaa", "d_allergybillaaaaaaaaa");
        let gone = [paid, unpaid];
        let marked = [payment("o_paidaaaaaaaaaaaaaaaa", paid, "12.00")];
        let v = built(&index_without(&gone), &events_without(&gone), &marked);
        let line = |may: &[&str]| in_error(&v, &|id| may.contains(&id));
        let says = |s: &str| Some(s.to_string());
        assert_eq!(
            line(&[paid]),
            says("1 bill entered in error, with a payment you marked")
        );
        assert_eq!(
            line(&gone),
            says("2 bills entered in error, 1 with a payment you marked")
        );
        assert_eq!(line(&[unpaid]), says("1 bill entered in error, not shown"));
        assert_eq!(line(&[]), None);
        assert_eq!(not_applied(&v), BTreeSet::from(["o_paidaaaaaaaaaaaaaaaa"]));
        assert_eq!(not_applied_on(&v, paid), 1);
        assert_eq!(not_applied_on(&v, unpaid), 0);
        assert!(!reasons(&v).iter().any(|(b, _)| gone.contains(b)));
        let both = [
            payment("o_paidaaaaaaaaaaaaaaaa", paid, "12.00"),
            payment("o_paidbbbbbbbbbbbbbbbb", unpaid, "12.00"),
        ];
        let v = built(&index_without(&gone), &events_without(&gone), &both);
        assert_eq!(
            in_error(&v, &all),
            says("2 bills entered in error, each with a payment you marked")
        );
    }

    #[test]
    fn a_receipt_in_error_pays_nothing_and_a_later_bill_in_error_follows_none() {
        let (receipt, later) = ("d_scanpaidtwoaaaaaaaaa", "d_visionlateraaaaaaaaa");
        let gone = [receipt, later];
        let v = built(&index_without(&gone), &events_without(&gone), &[]);
        let scan = bill(&v, SCAN[0]);
        assert_eq!(
            (&scan["paid_total"], &scan["left"], &scan["settled"]),
            (&json!("50.00"), &json!("40.00"), &json!(false))
        );
        let receipts = v["receipts"].as_array().unwrap();
        assert!(receipts.iter().all(|r| r["document"] != receipt));
        assert!(bill(&v, "d_visionbillaaaaaaaaaa")
            .get("superseded_by")
            .is_none());
        assert_eq!(
            v["in_error"],
            json!({receipt: {"as": "receipt"}, later: {"as": "bill"}})
        );
        // A desk payment entered in error is none.
        let desk = ["d_deskaaaaaaaaaaaaaaaa"];
        let v = built(&index_without(&desk), &events_without(&desk), &[]);
        assert!(!reasons(&v).iter().any(|(b, _)| *b == desk[0]));
    }

    /// A bill only one of its sources calls in error is counted once, and
    /// says that they differ.
    #[test]
    fn a_bill_its_sources_differ_on_is_counted_once_and_says_so() {
        let before = built(&index(), &events_without(&[]), &[]);
        let mut idx = index();
        says(&mut idx.documents[0], &["entered-in-error", "current"]);
        let mut v = built(&idx, &events_without(&[]), &[]);
        let b = v["bills"][SCAN[0]].as_object_mut().unwrap();
        assert_eq!(b.remove("differs"), Some(json!(true)));
        assert_eq!(v, before);
    }

    /// A claim entered in error is owed nothing, and is named.
    #[test]
    fn a_claim_in_error_is_in_no_share() {
        let claim = "r_fillingaaaaaaaaaaaaa";
        let mut idx = index();
        let source = serde_json::to_value(&idx.documents[0].provenance).unwrap();
        let record = json!({"id": claim, "kind": "claim", "key": "k", "display": "Filling",
            "status": "entered-in-error", "fields": {}, "provenance": [source]});
        idx.records = vec![serde_json::from_value(record).unwrap()];
        let v = built(&idx, &events_without(&[claim]), &[]);
        let nb = v["not_billed"].as_array().unwrap();
        assert!(nb.iter().all(|n| n["you_owe"] != "31.00"), "{nb:?}");
        assert_eq!(v["in_error"], json!({claim: {"as": "claim"}}));
        assert_eq!(in_error(&v, &all), None);
    }

    const PLANS: &str = include_str!("../tests/fixtures/bills/plans.json");

    /// The bills of the plan scenario, with the plan and charges `change`
    /// makes of it.
    fn on_plan(change: impl FnOnce(&mut Vec<Plan>, &mut Vec<crate::cards::Charge>)) -> Value {
        let f: Value = serde_json::from_str(PLANS).unwrap();
        let idx = index_of(serde_json::from_value(f["papers"].clone()).unwrap());
        let mut plans: Vec<Plan> = vec![serde_json::from_value(f["plan"].clone()).unwrap()];
        let mut cards = serde_json::from_value(f["charges"].clone()).unwrap();
        change(&mut plans, &mut cards);
        let texts = PersonText::new("p_test");
        build_with(&person(), &idx, &texts, &f["events"], &[], &cards, &plans)
    }

    const PLANNED: &str = "d_planbillaaaaaaaaaaaa";

    /// A bill on a plan has each month's charge on its day, a receipt and the
    /// card's charge of one month counted once, and is worth no call.
    #[test]
    fn a_plan_is_paid_by_its_months_charges_and_is_no_call() {
        let v = on_plan(|_, _| {});
        let b = bill(&v, PLANNED);
        let plan = &b["plan"];
        assert_eq!(
            (
                &plan["total"],
                &plan["paid_count"],
                &plan["left"],
                &plan["missed"]
            ),
            (&json!("100.00"), &json!(2), &json!("40.00"), &json!(0)),
            "{plan}"
        );
        let days: Vec<&str> = plan["schedule"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["due"].as_str().unwrap())
            .collect();
        assert_eq!(
            days,
            ["2024-02-15", "2024-03-15", "2024-04-15", "2024-05-15"]
        );
        assert_eq!(plan["schedule"][3]["amount"], "10.00");
        assert_eq!(
            (&b["paid_total"], &b["left"], &b["settled"]),
            (&json!("60.00"), &json!("40.00"), &json!(false)),
            "{b}"
        );
        let uncounted = |p: &&Value| p["counted"] == false;
        assert_eq!(
            b["paid"]
                .as_array()
                .unwrap()
                .iter()
                .filter(uncounted)
                .count(),
            1
        );
        // What another card or another shop charged is none of it.
        let card = |tx: &str| {
            let of = |r: &&Value| r["evidence"]["transaction"] == tx;
            v["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(of)
                .unwrap()
                .clone()
        };
        assert_eq!(card("tx-mar")["applied"][0]["bill"], PLANNED);
        for tx in ["tx-other-card", "tx-other-shop"] {
            assert!(card(tx).get("applied").is_none(), "{tx}");
        }
        assert!(!reasons(&v).iter().any(|(b, _)| *b == PLANNED), "{v}");
        assert!(agreed(&v).contains(PLANNED));
        // Its agreement and its charges are as private as it is.
        let agreement = (PLANNED.to_string(), "d_agreementaaaaaaaaaaa".to_string());
        assert!(ties(&v).contains(&agreement));
        assert!(record_ties(&v)
            .iter()
            .any(|(of, id)| of == PLANNED && card("tx-mar")["card"] == id.as_str()));
        // In words, on a day: what is due before it and not seen is said.
        assert_eq!(
            crate::plans::said(plan, "2024-03-20"),
            "on a payment plan: 2 of 4 paid, 40.00 USD left, next 30.00 about 2024-04-15"
        );
        assert_eq!(
            crate::plans::said(plan, "2024-04-20"),
            "on a payment plan: 2 of 4 paid, 40.00 USD left, next 10.00 on 2024-05-15, no payment seen yet for about 2024-04-15"
        );
    }

    /// A due day the cards were read past with no charge is missed, and worth
    /// a call; a charge that comes late pays it.
    #[test]
    fn a_missed_payment_is_a_call_until_a_late_charge_pays_it() {
        let checked = |plans: &mut Vec<Plan>| plans[0].checked = vec!["2024-04-15".into()];
        let v = on_plan(|plans, _| checked(plans));
        let call = row(&v, "worth_a_call", "reason", "plan_missed");
        assert_eq!(
            (&call["bill"], &call["missed"], &call["asked"]),
            (&json!(PLANNED), &json!(["2024-04-15"]), &json!("30.00"))
        );
        assert!(!agreed(&v).contains(PLANNED));
        let v = on_plan(|plans, cards| {
            checked(plans);
            cards[2].card_last4 = Some("0000".into());
            cards[2].date = "2024-05-02".into();
        });
        assert_eq!(bill(&v, PLANNED)["plan"]["paid_count"], 3);
        assert!(reasons(&v).iter().all(|(_, r)| *r != "plan_missed"), "{v}");
        // One known only from the card's alert is neither paid nor missed.
        let v = on_plan(|plans, cards| {
            checked(plans);
            cards[2].card_last4 = None;
            cards[2].pending = true;
        });
        let plan = &bill(&v, PLANNED)["plan"];
        assert_eq!(
            (&plan["paid_count"], &plan["missed"]),
            (&json!(2), &json!(0))
        );
        assert!(plan["schedule"][2].get("pending").is_some());
    }

    /// A plan paid in full settles its bill and the statement sent meanwhile,
    /// though the bill asked for more than the plan came to.
    #[test]
    fn a_plan_paid_in_full_settles_its_bill() {
        let v = on_plan(|plans, _| {
            plans[0].payments = 2;
            plans[0].last = "2024-03-15".into();
            plans[0].last_amount = None;
        });
        let b = bill(&v, PLANNED);
        assert_eq!(
            (&b["plan"]["complete"], &b["left"], &b["settled"]),
            (&json!(true), &json!("0.00"), &json!(true))
        );
    }

    /// A plan says which other bill it pays: that one is on it whatever it
    /// asks and whatever account it prints, once, and is settled with it.
    #[test]
    fn a_plan_pays_every_bill_it_names() {
        let er = "d_erbillaaaaaaaaaaaaaa";
        let v = on_plan(|plans, _| plans[0].also = vec![er.into()]);
        assert_eq!(bill(&v, er)["plan_on"], PLANNED);
        assert_eq!(bill(&v, er)["settled"], false);
        assert_eq!(bill(&v, PLANNED)["plan"]["total"], "100.00", "counted once");
        assert_eq!(bill(&v, PLANNED)["plan"]["also"], json!([er]));
        assert!(agreed(&v).contains(er));
        assert!(reasons(&v).iter().all(|(b, _)| *b != er), "{v}");
        assert!(ties(&v).contains(&(er.to_string(), PLANNED.to_string())));
        let v = on_plan(|plans, _| {
            plans[0].also = vec![er.into()];
            plans[0].payments = 2;
            plans[0].last = "2024-03-15".into();
            plans[0].last_amount = None;
        });
        assert_eq!(
            (&bill(&v, er)["left"], &bill(&v, er)["settled"]),
            (&json!("0.00"), &json!(true))
        );
    }

    /// A source's bill on a plan: its payments and the card's pay the months,
    /// a month read past with none is missed, and the last one settles it
    /// whatever the source still says is owed.
    #[test]
    fn a_plan_on_a_sources_bill_is_paid_by_its_payments() {
        let f: Value = serde_json::from_str(FROM_SOURCES).unwrap();
        let mut idx = index_of(Vec::new());
        let records: Vec<crate::model::Record> =
            serde_json::from_value(f["records"].clone()).unwrap();
        let id = "r_eyebillaaaaaaaaaaaaa";
        let bill = records.iter().find(|r| r.id == id).unwrap();
        let mut pay = records
            .iter()
            .find(|r| r.id == "r_deskpayaaaaaaaaaaaaa")
            .unwrap()
            .clone();
        pay.date = Some("2024-07-20".into());
        pay.fields
            .insert("provider".into(), json!("Example Eye Office"));
        pay.fields.insert(
            "amount".into(),
            json!({"amount": "5.00", "currency": "USD"}),
        );
        idx.records = vec![bill.clone(), pay.clone()];
        let p: Value = serde_json::from_str(PLANS).unwrap();
        let mut plan: Plan = serde_json::from_value(p["plan"].clone()).unwrap();
        plan.document = id.into();
        plan.amount.amount = "5.00".into();
        plan.last_amount = None;
        plan.payments = 2;
        plan.first = "2024-07-20".into();
        plan.last = "2024-08-20".into();
        plan.checked = vec!["2024-08-20".into()];
        let build = |cards: &[crate::cards::Charge]| {
            let texts = PersonText::new("p_test");
            let events = json!({"events": []});
            build_with(
                &person(),
                &idx,
                &texts,
                &events,
                &[],
                cards,
                &[plan.clone()],
            )
        };
        let v = build(&[]);
        let applied = &row(&v, "payments", "record", &pay.id)["applied"][0];
        assert_eq!(
            (&applied["bill"], &applied["plan"]),
            (&json!(id), &json!(plan.id)),
            "{v}"
        );
        let b = &v["bills"][id];
        assert_eq!(
            (&b["plan"]["paid_count"], &b["settled"]),
            (&json!(1), &json!(false)),
            "{b}"
        );
        let call = row(&v, "worth_a_call", "reason", "plan_missed");
        assert_eq!(
            (&call["bill"], &call["missed"]),
            (&json!(id), &json!(["2024-08-20"]))
        );
        let charge = json!({"transaction": "tx-eye", "merchant": "Example Eye Office",
            "date": "2024-08-21", "amount": {"amount": "5.00", "currency": "USD"}, "card_last4": "0000"});
        let v = build(&[serde_json::from_value(charge).unwrap()]);
        let b = &v["bills"][id];
        assert_eq!(
            (&b["plan"]["complete"], &b["left"], &b["settled"]),
            (&json!(true), &json!("0.00"), &json!(true)),
            "{b}"
        );
        assert_eq!(v["cards"][0]["applied"][0]["equals"], "plan");
        assert!(reasons(&v).iter().all(|(_, r)| *r != "plan_missed"), "{v}");
    }

    /// A later statement of the same account is the plan's; another visit's
    /// bill from the same hospital is neither the plan's nor a replacement.
    #[test]
    fn only_the_same_account_or_visit_replaces_a_bill() {
        let v = on_plan(|_, _| {});
        let next = bill(&v, "d_nextstatementaaaaaaa");
        assert_eq!(next["plan_on"], PLANNED);
        assert!(agreed(&v).contains("d_nextstatementaaaaaaa"));
        assert_eq!(bill(&v, PLANNED)["superseded_by"], "d_nextstatementaaaaaaa");
        let er = bill(&v, "d_erbillaaaaaaaaaaaaaa");
        assert!(
            er.get("superseded_by").is_none() && er.get("plan_on").is_none(),
            "{er}"
        );
        // Privacy still follows every bill of one biller.
        let f: Value = serde_json::from_str(PLANS).unwrap();
        let idx = index_of(serde_json::from_value(f["papers"].clone()).unwrap());
        let er = |(a, _): &(String, String)| a == "d_erbillaaaaaaaaaaaaaa";
        assert!(may_repeat(&idx).iter().any(er));
    }

    /// A bill of a visit with several claims, all owed nothing, asks for more.
    #[test]
    fn a_bill_of_claims_owed_nothing_is_worth_a_call() {
        let v = paid_share_with(&[], |v| {
            for c in v["events"]["events"][0]["members"].as_array_mut().unwrap() {
                if c["kind"] == "claim" {
                    c["you_owe"] = json!("0.00");
                }
            }
        });
        let id = "d_twoclaimbillaaaaaaaa";
        let call = row(&v, "worth_a_call", "bill", id);
        assert_eq!(
            (&call["reason"], &call["owed"]),
            (&json!("asks_more"), &json!("0.00")),
            "{v}"
        );
    }
}
