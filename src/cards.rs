//! Card charges as evidence of what was paid at a visit (0.9.18 and later).
//!
//! `medrec bills cards` reads the household's card transactions from
//! Huishouden Spending (`hh data spending transactions`, schema
//! `huishouden.spending_transactions/1`), keeps the charges of the
//! organizations a person's events are of, and writes them to the person's
//! `marks.json` as `cards`. The bills match them at every views write
//! (`crate::bills`), so a charge follows its visit as the events change.
//! It reads Spending only: nothing is written there.

use std::collections::BTreeSet;
use std::process::{Command, Stdio};

use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claims::{decimal, units};
use crate::model::Amount;

/// What Spending's transactions read is.
pub const SPENDING_SCHEMA: &str = "huishouden.spending_transactions/1";
/// How many days after a visit's last day a charge can pay it.
pub const WINDOW_DAYS: i64 = 30;
/// How near a settled charge makes a pending one of the same shop the same
/// charge, and a payment record of the same amount the same payment.
pub const NEAR_DAYS: i64 = 3;
/// The longest range one read of Spending covers.
const READ_DAYS: i64 = 92;
/// The program that reads Spending; a test names a stand-in.
const HH: &str = "hh";
const TEST_HH: &str = "MEDREC_TEST_HH";

/// A charge kept as evidence (`marks.json` `cards`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Charge {
    /// Spending's id for it, which a statement keeps when it replaces the
    /// card alert the charge came from.
    pub transaction: String,
    /// The shop, cleaned as Spending names it.
    pub merchant: String,
    /// `YYYY-MM-DD`, the day of the charge.
    pub date: String,
    pub amount: Amount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_last4: Option<String>,
    /// Known only from the card's alert email: never marks a visit paid.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

impl Charge {
    /// Its id in the views: `c_` and 20 base32 characters of the SHA-256 of
    /// the person's id and the transaction's.
    pub fn id(&self, person: &str) -> String {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(format!("{person}|{}", self.transaction).as_bytes());
        crate::ids::from_digest("c", &digest)
    }
}

/// When the cards were read (`marks.json` `cards_read`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadAt {
    pub at: String,
    pub from: String,
    pub to: String,
}

/// One transaction as Spending gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Transaction {
    pub id: String,
    pub date: String,
    pub merchant: String,
    /// Ten-thousandths: positive for a charge, negative for a refund or a
    /// payment.
    pub amount: i128,
    pub currency: String,
    pub kind: String,
    pub last4: Option<String>,
    pub pending: bool,
}

/// What a read of Spending gave.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Read {
    pub transactions: Vec<Transaction>,
    /// A page said a day had more transactions than it lists (`day_cut`).
    pub cut: bool,
}

fn usage(m: impl Into<String>) -> CliError {
    CliError::Usage(m.into())
}

/// Spending's answer, a page of it (`data`, or the whole `{ok, data}`), or
/// a list of either.
pub fn parse(v: &Value) -> Result<Read, CliError> {
    let mut out = Read::default();
    let pages: Vec<&Value> = match v.as_array() {
        Some(a) => a.iter().collect(),
        None => vec![v],
    };
    for page in pages {
        if page.get("ok") == Some(&Value::Bool(false)) {
            return Err(usage("Spending refused the read"));
        }
        let data = page.get("data").unwrap_or(page);
        if data.get("schema").and_then(Value::as_str) != Some(SPENDING_SCHEMA) {
            return Err(usage(format!("not a read of {SPENDING_SCHEMA}")));
        }
        out.cut |= data.get("day_cut").is_some_and(|d| !d.is_null());
        for t in data["transactions"].as_array().into_iter().flatten() {
            if let Some(t) = transaction(t) {
                out.transactions.push(t);
            }
        }
    }
    // One transaction once, though two pages or two reads list it.
    let mut seen = BTreeSet::new();
    out.transactions.retain(|t| seen.insert(t.id.clone()));
    Ok(out)
}

fn transaction(t: &Value) -> Option<Transaction> {
    let text = |k: &str| t.get(k).and_then(Value::as_str).map(str::to_string);
    let amount = match t.get("amount")? {
        Value::Number(n) => units(&n.to_string())?,
        Value::String(s) => units(s)?,
        _ => return None,
    };
    let date = text("date")?;
    crate::events::day(&date)?;
    Some(Transaction {
        id: text("id")?,
        date,
        merchant: text("merchant")
            .or_else(|| text("description"))
            .unwrap_or_default(),
        amount,
        currency: text("currency").unwrap_or_else(|| "USD".into()),
        kind: text("kind").unwrap_or_else(|| "charge".into()),
        last4: text("last4").filter(|l| l.len() == 4 && l.bytes().all(|b| b.is_ascii_digit())),
        pending: t.get("pending").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// What became of the transactions read, counted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Cleaned {
    /// Payments of a card's balance: never a visit's.
    pub card_payments: usize,
    /// Charges a refund cancels, and the refunds.
    pub refunded: usize,
    /// Refunds of no charge read.
    pub refunds_alone: usize,
    /// Pending charges a settled one of the same shop near them replaces.
    pub pending_replaced: usize,
}

/// The charges that can be evidence: no card payment, no charge a refund
/// cancels (the same shop and amount, on or after its day), and no pending
/// charge a settled one of the same shop within [`NEAR_DAYS`] stands for.
pub fn charges(txs: &[Transaction]) -> (Vec<Charge>, Cleaned) {
    let mut counted = Cleaned::default();
    let shop = |t: &Transaction| t.merchant.trim().to_lowercase();
    let at = |t: &Transaction| crate::events::day(&t.date).unwrap_or(i64::MIN);
    let mut live: Vec<&Transaction> = Vec::new();
    for t in txs {
        match t.kind.as_str() {
            "payment" => counted.card_payments += 1,
            "charge" if t.amount > 0 => live.push(t),
            _ => {}
        }
    }
    // Oldest first, so a refund takes the latest charge before it.
    live.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    let mut refunds: Vec<&Transaction> = txs
        .iter()
        .filter(|t| t.kind == "refund" || (t.kind == "charge" && t.amount < 0))
        .collect();
    refunds.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    let mut gone: BTreeSet<&str> = BTreeSet::new();
    for r in refunds {
        let of = live.iter().rev().find(|c| {
            !gone.contains(c.id.as_str())
                && shop(c) == shop(r)
                && c.amount == -r.amount
                && c.currency == r.currency
                && at(c) <= at(r)
        });
        match of {
            Some(c) => {
                gone.insert(c.id.as_str());
                counted.refunded += 2;
            }
            None => counted.refunds_alone += 1,
        }
    }
    live.retain(|c| !gone.contains(c.id.as_str()));
    let settled: Vec<&Transaction> = live.iter().filter(|c| !c.pending).copied().collect();
    let mut out = Vec::new();
    for c in &live {
        if c.pending
            && settled
                .iter()
                .any(|s| shop(s) == shop(c) && (at(s) - at(c)).abs() <= NEAR_DAYS)
        {
            counted.pending_replaced += 1;
            continue;
        }
        out.push(Charge {
            transaction: c.id.clone(),
            merchant: c.merchant.clone(),
            date: c.date.clone(),
            amount: Amount {
                amount: decimal(c.amount),
                currency: c.currency.clone(),
            },
            card_last4: c.last4.clone(),
            pending: c.pending,
        });
    }
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.transaction.cmp(&b.transaction)));
    (out, counted)
}

/// The charges of a person's: of an organization one of their events is
/// of (its place, or a claim's provider), from its first day to
/// [`WINDOW_DAYS`] after its last.
pub fn of_person(charges: &[Charge], events: &Value) -> Vec<Charge> {
    let evs: Vec<&Value> = events["events"].as_array().into_iter().flatten().collect();
    charges
        .iter()
        .filter(|c| {
            let Some(on) = crate::events::day(&c.date) else {
                return false;
            };
            evs.iter()
                .any(|ev| in_window(ev, on) && of_org(ev, &c.merchant))
        })
        .cloned()
        .collect()
}

/// A day from an event's first to [`WINDOW_DAYS`] after its last.
pub fn in_window(ev: &Value, on: i64) -> bool {
    let at = |k: &str| {
        ev.get(k)
            .and_then(Value::as_str)
            .and_then(crate::events::day)
    };
    match (at("start"), at("end")) {
        (Some(st), Some(en)) => st <= on && on <= en + WINDOW_DAYS,
        _ => false,
    }
}

/// An event is of the shop's organization: by its place, or a claim's
/// provider.
pub fn of_org(ev: &Value, merchant: &str) -> bool {
    let merchant = merchant.trim();
    if merchant.is_empty() {
        return false;
    }
    let same = |v: Option<&str>| v.is_some_and(|x| crate::events::same_org(merchant, x));
    same(ev.get("place").and_then(Value::as_str))
        || ev["members"].as_array().into_iter().flatten().any(|m| {
            m.get("kind").and_then(Value::as_str) == Some("claim")
                && same(m.get("provider").and_then(Value::as_str))
        })
}

/// Read Spending from `since` to `until` through `hh`, as the signed-in
/// person: [`READ_DAYS`] at a time, each range's pages followed to the end.
/// `hh`'s own output stays out: only its exit code is said.
pub fn read_spending(since: &str, until: &str, household: Option<&str>) -> Result<Read, CliError> {
    let (Some(from), Some(to)) = (crate::events::day(since), crate::events::day(until)) else {
        return Err(usage("--since and the day it reads to are YYYY-MM-DD"));
    };
    if from > to {
        return Err(usage("--since is after the day it reads to"));
    }
    let program = std::env::var(TEST_HH).unwrap_or_else(|_| HH.into());
    let mut pages = Vec::new();
    let mut start = from;
    while start <= to {
        let end = (start + READ_DAYS - 1).min(to);
        let mut range = Some((crate::events::iso(start), crate::events::iso(end)));
        while let Some((a, b)) = range.take() {
            let mut cmd = Command::new(&program);
            cmd.args([
                "data",
                "spending",
                "transactions",
                "--from",
                &a,
                "--to",
                &b,
                "--json",
            ]);
            if let Some(h) = household {
                cmd.args(["--household", h]);
            }
            let out = cmd
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map_err(|_| CliError::Other("hh could not be run: is it installed?".into()))?;
            if !out.status.success() {
                let code = out
                    .status
                    .code()
                    .map_or("a signal".into(), |c| c.to_string());
                return Err(CliError::Other(format!(
                    "hh data spending transactions exited {code}; run it in a terminal to see why"
                )));
            }
            let page: Value = serde_json::from_slice(&out.stdout)
                .map_err(|_| CliError::Other("hh gave what is not JSON".into()))?;
            let next = page
                .pointer("/data/next")
                .filter(|n| !n.is_null())
                .and_then(|n| {
                    Some((
                        n.get("from")?.as_str()?.to_string(),
                        n.get("to")?.as_str()?.to_string(),
                    ))
                });
            pages.push(page);
            range = next;
        }
        start = end + 1;
    }
    parse(&Value::Array(pages))
}

/// A person's card charges counted, as the bills would match them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Matched {
    /// Charges of an organization of the person's events, in the window.
    pub kept: usize,
    /// Each paid a visit's whole share.
    pub matched: usize,
    /// Each equalled one claim's share of a visit, the rest still owed.
    pub partial: usize,
    /// Matched, but known only from a card alert: not paid until settled.
    pub pending: usize,
    /// Fit two or more visits, and pay neither.
    pub conflict: usize,
    /// The same payment as one the source gives.
    pub same_as_payment: usize,
    /// Kept, and paid no visit.
    pub unmatched: usize,
    /// The claims the charges met.
    pub claims_met: usize,
}

fn rows(bills: &Value) -> Vec<&Value> {
    bills["cards"].as_array().into_iter().flatten().collect()
}

/// Count a person's card rows of a bills build.
pub fn matched(bills: &Value) -> Matched {
    let mut m = Matched::default();
    for r in rows(bills) {
        m.kept += 1;
        let applied = r["applied"].as_array().and_then(|a| a.first());
        if r.get("same_as").is_some() {
            m.same_as_payment += 1;
        } else if r["conflict"] == true {
            m.conflict += 1;
        } else if let Some(a) = applied {
            if a["pending"] == true {
                m.pending += 1;
            } else {
                if a["equals"] == "claim" {
                    m.partial += 1;
                } else {
                    m.matched += 1;
                }
                m.claims_met += a["claims"].as_array().map_or(0, Vec::len);
            }
        } else {
            m.unmatched += 1;
        }
    }
    m
}

/// What changed of a person's card matches between two builds: by charge,
/// the event it paid (or was pending at).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changed {
    /// Charges that pay a visit now and did not.
    pub gained: usize,
    /// Charges that paid a visit and now pay none: a moved date, a visit
    /// gone, a refund.
    pub lost: usize,
    /// Charges that pay another visit than they did.
    pub moved: usize,
}

pub fn changed(before: &Value, after: &Value) -> Changed {
    let of = |b: &Value| -> std::collections::BTreeMap<String, String> {
        rows(b)
            .into_iter()
            .filter_map(|r| {
                let a = r["applied"].as_array()?.first()?;
                Some((
                    r["card"].as_str()?.to_string(),
                    a["event"].as_str()?.to_string(),
                ))
            })
            .collect()
    };
    let (was, now) = (of(before), of(after));
    let mut c = Changed::default();
    for (id, ev) in &now {
        match was.get(id) {
            None => c.gained += 1,
            Some(w) if w != ev => c.moved += 1,
            _ => {}
        }
    }
    c.lost = was.keys().filter(|id| !now.contains_key(*id)).count();
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tx(id: &str, day: &str, shop: &str, amount: f64, kind: &str, pending: bool) -> Value {
        json!({"id": id, "date": day, "description": shop.to_uppercase(), "merchant": shop,
               "amount": amount, "currency": "USD", "kind": kind, "card": "Example card",
               "last4": "0000", "source": if pending { "alert" } else { "statement" },
               "pending": pending, "category": "Medical", "counted": true, "url": "https://example.invalid"})
    }

    /// A read's pages are one list of transactions; a refund cancels the
    /// charge it refunds; a card payment is no visit's; a pending charge a
    /// settled one near it stands for goes.
    #[test]
    fn a_read_is_cleaned_of_refunds_payments_and_replaced_alerts() {
        let page = |txs: Vec<Value>, cut: Option<&str>| {
            json!({"ok": true, "tool": "spending_transactions", "household": "h_example", "lang": "en", "text": "",
                   "data": {"schema": SPENDING_SCHEMA, "household": "h_example", "from": "2024-05-01",
                            "to": "2024-05-31", "clipped": false, "time_zone": "America/New_York",
                            "currency": "USD", "complete": true, "next": null, "day_cut": cut,
                            "count": txs.len(), "transactions": txs, "url": "https://example.invalid"}})
        };
        let read = parse(&json!([
            page(
                vec![
                    tx(
                        "t1",
                        "2024-05-08",
                        "Example Valley Clinic",
                        25.0,
                        "charge",
                        false
                    ),
                    tx(
                        "t2",
                        "2024-05-09",
                        "Example Valley Clinic",
                        25.0,
                        "charge",
                        true
                    ),
                    tx(
                        "t3",
                        "2024-05-12",
                        "Example Lake Dental",
                        40.0,
                        "charge",
                        false
                    ),
                    tx(
                        "t4",
                        "2024-05-14",
                        "Example Lake Dental",
                        -40.0,
                        "refund",
                        false
                    ),
                ],
                None
            ),
            page(
                vec![
                    tx(
                        "t1",
                        "2024-05-08",
                        "Example Valley Clinic",
                        25.0,
                        "charge",
                        false
                    ),
                    tx(
                        "t5",
                        "2024-05-20",
                        "Example Card Payment",
                        -500.0,
                        "payment",
                        false
                    ),
                    tx(
                        "t6",
                        "2024-05-21",
                        "Example Valley Clinic",
                        12.5,
                        "charge",
                        true
                    ),
                ],
                Some("2024-05-21")
            ),
        ]))
        .unwrap();
        assert_eq!(read.transactions.len(), 6, "t1 once");
        assert!(read.cut);
        let (charges, cleaned) = charges(&read.transactions);
        let ids: Vec<&str> = charges.iter().map(|c| c.transaction.as_str()).collect();
        assert_eq!(ids, ["t1", "t6"]);
        assert_eq!(charges[0].amount.amount, "25.00");
        assert!(charges[1].pending);
        assert_eq!(
            cleaned,
            Cleaned {
                card_payments: 1,
                refunded: 2,
                refunds_alone: 0,
                pending_replaced: 1
            }
        );
        // Not a read of Spending's transactions.
        assert!(parse(&json!({"data": {"schema": "other/1"}})).is_err());
        assert!(parse(&json!({"ok": false})).is_err());
    }

    /// The charges kept for a person: of an organization one of their events
    /// is of, from its first day to 30 days after its last.
    #[test]
    fn a_person_keeps_the_charges_of_their_visits_shops() {
        let events = json!({"events": [{"id": "e_oneaaaaaaaaaaaaaaaaa", "start": "2024-05-06", "end": "2024-05-06",
            "place": "Example Valley Clinic", "members": []}]});
        let c = |shop: &str, day: &str| Charge {
            transaction: format!("{shop}{day}"),
            merchant: shop.into(),
            date: day.into(),
            amount: Amount {
                amount: "1.00".into(),
                currency: "USD".into(),
            },
            card_last4: None,
            pending: false,
        };
        let kept = of_person(
            &[
                c("Example Valley Clinic", "2024-05-06"),
                c("Example Valley Clinic", "2024-06-05"),
                c("Example Valley Clinic", "2024-06-06"),
                c("Example Valley Clinic", "2024-05-05"),
                c("Example Tea House", "2024-05-07"),
            ],
            &events,
        );
        let days: Vec<&str> = kept.iter().map(|c| c.date.as_str()).collect();
        assert_eq!(days, ["2024-05-06", "2024-06-05"]);
        // Ids name the person and the transaction, nothing else.
        let a = c("Example Valley Clinic", "2024-05-06");
        assert_ne!(a.id("p_one"), a.id("p_two"));
        assert!(crate::ids::is_valid("c", &a.id("p_one")));
    }
}
