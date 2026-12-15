//! Payment plans on bills (`marks.json` `plans`, 0.12.0 and later): what the
//! household agreed with a biller (so much a month, so many times, from one
//! day to another), the days each payment falls due, and which card charge,
//! receipt or payment paid each. `crate::bills` puts a plan on its bill
//! (docs/data-contract.md, "Payment plans").

use std::collections::BTreeSet;

use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::claims::{decimal, units};
use crate::events::{day, iso, same_org};
use crate::marks::{failed, Failed, READ, RECORDS, WRITE};
use crate::model::{Amount, Person, PersonIndex};

/// How near its due day a payment is that day's, before or after. One still
/// not seen this many days after is missed, once the card was read that far.
pub const NEAR_DAYS: i64 = 10;
/// How long after its due day a late payment can still be a missed one's.
pub const LATE_DAYS: i64 = 45;
/// The most payments a plan has.
const MOST: u32 = 120;

/// A plan the household recorded on a bill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    /// The bill: a `bill` document (`d_…`), or a source's bill (`r_…`).
    pub document: String,
    /// Other bills the plan pays too, such as a second statement of the same
    /// account: `bill` documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
    /// Each payment.
    pub amount: Amount,
    /// The last payment, when it is another amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_amount: Option<String>,
    pub payments: u32,
    /// `YYYY-MM-DD`: the first payment's day, then the same day each month.
    pub first: String,
    /// The last payment's day.
    pub last: String,
    /// `last` is worked out from the first one and how many there are, not
    /// said by the household.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub last_derived: bool,
    /// The last four digits of the card it is charged to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_last4: Option<String>,
    /// The shop the card shows for it, when it is not the bill's organization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merchant: Option<String>,
    /// The agreement, a document of the person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement: Option<String>,
    pub at: String,
    /// The due days whose card charges a read of Spending covered whole,
    /// [`NEAR_DAYS`] on both sides, and that had no charge that may be the
    /// payment: one of them with no payment is missed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checked: Vec<String>,
    /// What a later medrec writes here, kept as it is.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// What the household says of a plan, to record.
#[derive(Debug, Clone, Default)]
pub struct Terms {
    pub also: Vec<String>,
    pub amount: String,
    pub last_amount: Option<String>,
    pub payments: u32,
    pub first: String,
    pub last: Option<String>,
    pub card_last4: Option<String>,
    pub merchant: Option<String>,
    pub agreement: Option<String>,
}

/// One payment of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub on: i64,
    pub amount: i128,
    /// Its day is worked out, a month after the one before, and not said.
    pub derived: bool,
}

/// The day `n` months after `first`, or that month's last day when it has no
/// such day.
fn months_after(first: &str, n: u32) -> Option<String> {
    let mut parts = first.split('-').map(|x| x.parse::<u32>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    // A plan is read from a file anyone can edit.
    if y > 9999 || !(1..=12).contains(&m) || !(1..=31).contains(&d) || n > MOST {
        return None;
    }
    let month = y * 12 + (m - 1) + n;
    (1..=d)
        .rev()
        .map(|d| format!("{:04}-{:02}-{d:02}", month / 12, month % 12 + 1))
        .find(|s| day(s).is_some())
}

impl Plan {
    /// Its payments in order, none when it does not read.
    pub fn dues(&self) -> Vec<Due> {
        let Some(each) = units(&self.amount.amount) else {
            return Vec::new();
        };
        let last = self.last_amount.as_deref().and_then(units).unwrap_or(each);
        let n = self.payments.min(MOST);
        (0..n)
            .map_while(|i| {
                let end = i + 1 == n;
                let (on, derived) = match end {
                    true => (self.last.clone(), self.last_derived),
                    false => (months_after(&self.first, i)?, i > 0),
                };
                let amount = if end { last } else { each };
                Some(Due {
                    on: day(&on)?,
                    amount,
                    derived,
                })
            })
            .collect()
    }

    /// Whether a payment of `paid` on a day can be one of its payments.
    pub fn fits(&self, paid: &(i128, String), on: i64) -> bool {
        paid.1 == self.amount.currency
            && self
                .dues()
                .iter()
                .any(|d| d.amount == paid.0 && d.on - NEAR_DAYS <= on && on <= d.on + LATE_DAYS)
    }

    /// Whether a card charge can be one of its payments: of the bill's
    /// organization `org` or the shop the plan names, on its card where both
    /// give one, and of an amount and day of it.
    pub fn charged(&self, org: &str, c: &crate::cards::Charge) -> bool {
        let shop = |name: &str| !name.trim().is_empty() && same_org(name, &c.merchant);
        let card = match (&self.card_last4, &c.card_last4) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        card && (shop(org) || self.merchant.as_deref().is_some_and(shop))
            && units(&c.amount.amount)
                .zip(day(&c.date))
                .is_some_and(|(u, on)| self.fits(&(u, c.amount.currency.clone()), on))
    }

    /// Note the due days a read of the cards covered whole and found no charge
    /// for: `read` says whether a day was read, and `kept` are the charges
    /// kept, one that fits two people's plans or is pending too. Only a plan
    /// on a card is told by one. A day with a charge is not noted, so that a
    /// charge lost later (an older medrec drops a plan's) is no missed payment.
    pub fn check(&mut self, org: &str, kept: &[crate::cards::Charge], read: impl Fn(&str) -> bool) {
        if self.card_last4.is_none() {
            return;
        }
        let covered = |on: i64| (on - NEAR_DAYS..=on + NEAR_DAYS).all(|d| read(&iso(d)));
        let dues = self.dues();
        let charges: Vec<(i128, i64)> = kept
            .iter()
            .filter(|c| self.charged(org, c))
            .filter_map(|c| units(&c.amount.amount).zip(day(&c.date)))
            .collect();
        let found = |d: &Due| {
            let is = |(u, on): &(i128, i64)| *u == d.amount && (on - d.on).abs() <= NEAR_DAYS;
            charges.iter().any(is)
        };
        self.checked = dues
            .iter()
            .filter(|d| covered(d.on) || self.checked.contains(&iso(d.on)))
            .filter(|d| !found(d))
            .map(|d| iso(d.on))
            .collect();
    }
}

/// The organization of the bill a plan is on.
pub fn organization<'a>(idx: &'a PersonIndex, plan: &Plan) -> &'a str {
    let paper = idx.documents.iter().find(|d| d.id == plan.document);
    let record = || {
        let r = idx.records.iter().find(|r| r.id == plan.document)?;
        r.fields.get("provider")?.as_str()
    };
    paper
        .and_then(|d| d.organization.as_deref())
        .or_else(record)
        .unwrap_or("")
}

/// Whether a card charge pays one of the person's plans.
pub fn pays_one(idx: &PersonIndex, plans: &[Plan], c: &crate::cards::Charge) -> bool {
    plans.iter().any(|p| p.charged(organization(idx, p), c))
}

/// A payment that may be one of a plan's.
#[derive(Debug, Clone)]
pub struct Evidence {
    /// The payment record, receipt, household payment or card charge.
    pub id: String,
    pub on: i64,
    pub paid: (i128, String),
    /// As a bill's `paid` has it.
    pub row: Value,
    /// Known only from a card's alert.
    pub pending: bool,
}

impl Evidence {
    fn from(&self) -> &str {
        self.row["from"].as_str().unwrap_or("")
    }
}

/// A plan with what paid each of its payments.
pub struct Matched<'a> {
    pub plan: &'a Plan,
    dues: Vec<Due>,
    /// By payment: what paid it, then what tells of the same payment.
    by: Vec<Vec<Evidence>>,
}

/// Put each payment on the due day it is for. In order of day, then as given:
/// the nearest due day of its amount within [`NEAR_DAYS`]; one that day has
/// already, told another way (a receipt and the card's charge), is the same
/// payment. What is left pays the earliest missed payment of its amount, up
/// to [`LATE_DAYS`] late.
pub fn matched<'a>(plan: &'a Plan, mut evidence: Vec<Evidence>) -> Matched<'a> {
    let dues = plan.dues();
    let mut by: Vec<Vec<Evidence>> = vec![Vec::new(); dues.len()];
    evidence.retain(|e| e.paid.1 == plan.amount.currency);
    evidence.sort_by_key(|e| e.on);
    let mut late = Vec::new();
    for e in evidence {
        let mut near: Vec<usize> = (0..dues.len())
            .filter(|i| dues[*i].amount == e.paid.0 && (dues[*i].on - e.on).abs() <= NEAR_DAYS)
            .collect();
        near.sort_by_key(|i| (dues[*i].on - e.on).abs());
        // One way of telling it tells of one payment once.
        match near
            .into_iter()
            .find(|i| by[*i].iter().all(|x| x.from() != e.from()))
        {
            Some(i) => by[i].push(e),
            None => late.push(e),
        }
    }
    for e in late {
        let open = (0..dues.len()).find(|i| {
            let d = &dues[*i];
            d.amount == e.paid.0
                && d.on < e.on
                && e.on <= d.on + LATE_DAYS
                && by[*i].iter().all(|x| x.from() != e.from())
                // Told another way of a late payment: near it, not its due day.
                && by[*i].iter().all(|x| (x.on - e.on).abs() <= NEAR_DAYS)
        });
        if let Some(i) = open {
            by[i].push(e);
        }
    }
    // A settled payment is the one counted, before a pending charge.
    for of in &mut by {
        of.sort_by_key(|e| e.pending);
    }
    Matched { plan, dues, by }
}

impl Matched<'_> {
    /// Each payment found, with whether it is counted: not when pending, nor
    /// when another tells of the same payment.
    pub fn found(&self) -> impl Iterator<Item = (&Evidence, bool)> {
        self.by.iter().flat_map(|of| {
            of.iter()
                .enumerate()
                .map(|(i, e)| (e, i == 0 && !e.pending))
        })
    }

    pub fn total(&self) -> i128 {
        self.dues.iter().map(|d| d.amount).sum()
    }

    fn paid(&self, i: usize) -> bool {
        self.by[i].first().is_some_and(|e| !e.pending)
    }

    /// The day of the latest payment, once every one is paid.
    pub fn completed(&self) -> Option<i64> {
        let all = !self.dues.is_empty() && (0..self.dues.len()).all(|i| self.paid(i));
        let last = self
            .by
            .iter()
            .filter_map(|of| of.first())
            .map(|e| e.on)
            .max();
        last.filter(|_| all)
    }

    /// The payments missed: the card was read past each and shows none.
    pub fn missed(&self) -> Vec<&Due> {
        let checked = |d: &Due| self.plan.checked.contains(&iso(d.on));
        (0..self.dues.len())
            .filter(|i| self.by[*i].is_empty() && checked(&self.dues[*i]))
            .map(|i| &self.dues[i])
            .collect()
    }

    /// The `plan` of a bill in `bills.json`.
    pub fn json(&self) -> Value {
        let missed: BTreeSet<i64> = self.missed().iter().map(|d| d.on).collect();
        let paid: i128 = (0..self.dues.len())
            .filter(|i| self.paid(*i))
            .map(|i| self.dues[i].amount)
            .sum();
        let schedule: Vec<Value> = self
            .dues
            .iter()
            .zip(&self.by)
            .map(|(d, of)| {
                let mut row = json!({"due": iso(d.on), "amount": decimal(d.amount)});
                if let Some(e) = of.first() {
                    row[if e.pending { "pending" } else { "paid" }] = e.row.clone();
                }
                if d.derived {
                    row["derived"] = json!(true);
                }
                if missed.contains(&d.on) {
                    row["missed"] = json!(true);
                }
                row
            })
            .collect();
        let p = self.plan;
        let mut v = json!({
            "id": p.id,
            "amount": decimal(units(&p.amount.amount).unwrap_or(0)),
            "currency": p.amount.currency,
            "payments": self.dues.len(),
            "first": p.first,
            "last": p.last,
            "total": decimal(self.total()),
            "paid_count": (0..self.dues.len()).filter(|i| self.paid(*i)).count(),
            "paid_total": decimal(paid),
            "left": decimal(self.total() - paid),
            "complete": self.completed().is_some(),
            "missed": missed.len(),
            "schedule": schedule,
        });
        if !p.also.is_empty() {
            v["also"] = json!(p.also);
        }
        for (k, x) in [("card_last4", &p.card_last4), ("agreement", &p.agreement)] {
            if let Some(x) = x {
                v[k] = json!(x);
            }
        }
        v
    }
}

/// What a bill's `plan` comes to on the day `today`, in words, with no card
/// number: `on a payment plan: 2 of 12 paid, 750.00 USD left, next 75.00 on
/// 2027-02-20`. A day medrec worked out is `about` that day.
pub fn said(plan: &Value, today: &str) -> String {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    if plan["complete"] == true {
        return "payment plan paid in full".into();
    }
    let mut out = format!(
        "on a payment plan: {} of {} paid, {} {} left",
        plan["paid_count"],
        plan["payments"],
        text(plan, "left"),
        text(plan, "currency")
    );
    let rows: Vec<&Value> = plan["schedule"].as_array().into_iter().flatten().collect();
    let due = |r: &Value| match r["derived"] == true {
        true => format!("about {}", text(r, "due")),
        false => text(r, "due"),
    };
    let open = |r: &&&Value| r.get("paid").is_none() && r.get("pending").is_none();
    let next = rows
        .iter()
        .filter(open)
        .find(|r| text(r, "due").as_str() >= today);
    if let Some(r) = next {
        out.push_str(&format!(
            ", next {} {}{}",
            text(r, "amount"),
            if r["derived"] == true { "" } else { "on " },
            due(r)
        ));
    }
    let on = |rows: Vec<&&Value>| -> Option<String> {
        let days: Vec<String> = rows.iter().map(|r| due(r)).collect();
        (!days.is_empty()).then(|| days.join(", "))
    };
    if let Some(d) = on(rows.iter().filter(|r| r["missed"] == true).collect()) {
        out.push_str(&format!(", missed: {d}"));
    }
    let unseen = |r: &&&Value| r["missed"] != true && text(r, "due").as_str() < today;
    if let Some(d) = on(rows.iter().filter(open).filter(unseen).collect()) {
        out.push_str(&format!(", no payment seen yet for {d}"));
    }
    out
}

fn refused(m: String) -> Failed {
    Failed::Refused(CliError::Usage(m))
}

fn money_of(what: &str, s: &str) -> Result<String, Failed> {
    let s = s.trim_start_matches('$');
    let places = s.split('.').nth(1).map_or(0, str::len);
    match units(s).filter(|u| *u > 0 && places <= 2) {
        Some(u) => Ok(decimal(u)),
        None => Err(refused(format!(
            "{what} `{}` is not an amount above zero with at most two places",
            crate::printable(s)
        ))),
    }
}

fn date_of(what: &str, s: &str) -> Result<String, Failed> {
    day(s).map(iso).ok_or_else(|| {
        refused(format!(
            "{what} `{}` is not a date (YYYY-MM-DD)",
            crate::printable(s)
        ))
    })
}

/// The plan `t` says, on `document`: checked by itself, before the folder is
/// read.
pub fn of_terms(document: &str, t: &Terms) -> Result<Plan, Failed> {
    let amount = money_of("--amount", &t.amount)?;
    if !(1..=MOST).contains(&t.payments) {
        return Err(refused(format!("--payments is from 1 to {MOST}")));
    }
    let first = date_of("--first", &t.first)?;
    let end = months_after(&first, t.payments - 1)
        .ok_or_else(|| refused("--first is too late a date".into()))?;
    let last = match &t.last {
        None => end,
        Some(l) => {
            let l = date_of("--last", l)?;
            if l[..7] != end[..7] || l < first {
                return Err(refused(format!(
                    "{} monthly payments from {first} end in {}, not on {l}",
                    t.payments,
                    &end[..7]
                )));
            }
            l
        }
    };
    let last_amount = match &t.last_amount {
        None => None,
        Some(a) => Some(money_of("--last-amount", a)?).filter(|a| *a != amount),
    };
    if last_amount.as_deref().and_then(units) > units(&amount) {
        return Err(refused("--last-amount is above --amount".into()));
    }
    if let Some(c) = &t.card_last4 {
        if c.len() != 4 || !c.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refused("--card-last4 is four digits".into()));
        }
    }
    let merchant = t.merchant.as_deref().map(str::trim).map(str::to_string);
    if merchant
        .as_deref()
        .is_some_and(|m| m.is_empty() || m.chars().count() > 80)
    {
        return Err(refused("--merchant is 1 to 80 characters".into()));
    }
    Ok(Plan {
        id: crate::ids::new("o"),
        document: document.into(),
        also: t.also.clone(),
        amount: Amount {
            amount,
            currency: "USD".into(),
        },
        last_amount,
        payments: t.payments,
        first,
        last,
        last_derived: t.last.is_none() && t.payments > 1,
        card_last4: t.card_last4.clone(),
        merchant,
        agreement: t.agreement.clone(),
        at: crate::refresh::time::fmt(crate::refresh::time::now()),
        checked: Vec::new(),
        other: Map::new(),
    })
}

/// The bill a paper or record is of, by one id for all of its papers: the
/// source's bill that lists it, else its first paper.
fn statement<'a>(idx: &'a PersonIndex, id: &'a str) -> &'a str {
    let first = idx
        .documents
        .iter()
        .find(|d| d.id == id)
        .and_then(|d| d.same_statement_as.as_deref())
        .unwrap_or(id);
    let of = |r: &&crate::model::Record| {
        r.kind == "bill" && r.documents.iter().any(|d| d == id || d == first)
    };
    idx.records.iter().find(of).map_or(first, |r| r.id.as_str())
}

/// Put a plan on its bill, in memory: the person's marks with it, and whether
/// it is new. Refused when the bill is not the person's, or has another plan.
pub fn add(
    folder: &crate::folder::Folder,
    p: &Person,
    plan: Plan,
) -> Result<(crate::marks::Marks, Plan, bool), Failed> {
    let idx = folder.index(p).map_err(failed(RECORDS))?;
    let none = |id: &str| {
        Failed::Refused(CliError::NotFound(format!(
            "{} has no document {}",
            crate::printable(&p.name),
            crate::printable(id)
        )))
    };
    let paper = idx.documents.iter().find(|d| d.id == plan.document);
    let record = idx.records.iter().find(|r| r.id == plan.document);
    let is_bill = match (paper, record) {
        (Some(d), _) => d.doc_type.as_deref() == Some("bill"),
        (None, Some(r)) => r.kind == "bill",
        (None, None) => return Err(none(&plan.document)),
    };
    if !is_bill {
        return Err(refused(format!("{} is not a bill", plan.document)));
    }
    if let Some(a) = &plan.agreement {
        if !idx.documents.iter().any(|d| d.id == *a) {
            return Err(none(a));
        }
    }
    // Each bill once: not the plan's own, nor another copy of one.
    let mut of: BTreeSet<&str> = [statement(&idx, &plan.document)].into();
    for a in &plan.also {
        match idx.documents.iter().find(|d| d.id == *a) {
            None => return Err(none(a)),
            Some(d) if d.doc_type.as_deref() != Some("bill") => {
                return Err(refused(format!("{a} is not a bill")))
            }
            Some(_) if !of.insert(statement(&idx, a)) => {
                return Err(refused(format!(
                    "--also {a} is a bill the plan is on already"
                )))
            }
            Some(_) => {}
        }
    }
    let mut marks = folder.marks(p).map_err(failed(READ))?;
    let covers = |x: &Plan| {
        std::iter::once(&x.document)
            .chain(&x.also)
            .any(|d| of.contains(statement(&idx, d)))
    };
    if let Some(had) = marks.plans.iter().find(|x| covers(x)) {
        let same = Plan {
            id: had.id.clone(),
            document: had.document.clone(),
            at: had.at.clone(),
            checked: had.checked.clone(),
            other: had.other.clone(),
            ..plan
        };
        if same != *had {
            return Err(refused(format!(
                "a bill of it has another plan, {}: `medrec bills undo {}` drops it first",
                had.id, had.id
            )));
        }
        let had = had.clone();
        return Ok((marks, had, false));
    }
    marks.plans.push(plan.clone());
    Ok((marks, plan, true))
}

/// Drop a plan by its id.
pub fn undo(folder: &crate::folder::Folder, p: &Person, id: &str) -> Result<Plan, Failed> {
    let mut marks = folder.marks(p).map_err(failed(READ))?;
    let Some(i) = marks.plans.iter().position(|x| x.id == id) else {
        return Err(Failed::Refused(CliError::NotFound(format!(
            "no plan {}",
            crate::printable(id)
        ))));
    };
    let plan = marks.plans.remove(i);
    folder.save_marks(p, &marks).map_err(failed(WRITE))?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(payments: u32, first: &str, last: Option<&str>) -> Terms {
        Terms {
            amount: "30.00".into(),
            payments,
            first: first.into(),
            last: last.map(str::to_string),
            card_last4: Some("0000".into()),
            ..Default::default()
        }
    }

    fn plan(payments: u32, first: &str, last: Option<&str>) -> Result<Plan, Failed> {
        of_terms("d_billaaaaaaaaaaaaaaaa", &terms(payments, first, last))
    }

    #[test]
    fn a_month_without_the_day_takes_its_last_one() {
        let days = |p: &Plan| p.dues().iter().map(|d| iso(d.on)).collect::<Vec<_>>();
        let p = plan(4, "2023-12-31", None).unwrap();
        assert_eq!(
            days(&p),
            ["2023-12-31", "2024-01-31", "2024-02-29", "2024-03-31"]
        );
        let p = plan(2, "2024-01-15", Some("2024-02-20")).unwrap();
        assert_eq!(days(&p), ["2024-01-15", "2024-02-20"]);
    }

    #[test]
    fn terms_that_do_not_agree_are_refused() {
        assert!(
            plan(12, "2024-01-15", Some("2024-11-15")).is_err(),
            "eleven months on"
        );
        assert!(plan(0, "2024-01-15", None).is_err());
        assert!(plan(3, "2024-02-30", None).is_err());
        for (last_amount, card) in [(Some("31.00"), "0000"), (Some("0"), "0000"), (None, "000")] {
            let t = Terms {
                last_amount: last_amount.map(str::to_string),
                card_last4: Some(card.into()),
                ..terms(3, "2024-01-15", None)
            };
            assert!(of_terms("d_x", &t).is_err(), "{last_amount:?} {card}");
        }
    }

    /// A due day is checked once every day around it was read, by any read.
    #[test]
    fn a_due_day_is_checked_by_a_read_of_every_day_around_it() {
        let mut p = plan(3, "2024-01-15", None).unwrap();
        let check = |p: &mut Plan, kept: &[crate::cards::Charge], from: &str, to: &str| {
            p.check("Example Harbor Hospital", kept, |d| {
                from <= d && d <= to && d != "2024-03-10"
            })
        };
        check(&mut p, &[], "2024-01-01", "2024-02-24");
        assert_eq!(p.checked, ["2024-01-15"]);
        check(&mut p, &[], "2024-02-01", "2024-03-26");
        assert_eq!(p.checked, ["2024-01-15", "2024-02-15"]);
        // A day with a charge is not noted, whoever else it may be of.
        let charge: crate::cards::Charge = serde_json::from_value(json!({
            "transaction": "tx-feb", "merchant": "Example Harbor Hospital", "date": "2024-02-16",
            "amount": {"amount": "30.00", "currency": "USD"}, "card_last4": "0000",
            "other_person": true,
        }))
        .unwrap();
        check(&mut p, &[charge], "2024-02-01", "2024-02-29");
        assert_eq!(p.checked, ["2024-01-15"]);
        let mut unknown = Plan {
            card_last4: None,
            ..p.clone()
        };
        unknown.checked.clear();
        unknown.check("", &[], |_| true);
        assert!(unknown.checked.is_empty(), "no card, so no read tells");
    }

    /// A plan edited by hand or written by a later medrec can say anything.
    #[test]
    fn a_first_day_that_is_no_date_gives_no_payments() {
        let good = plan(3, "2024-01-15", None).unwrap();
        let (day, year) = (
            format!("2024-01-{}", u32::MAX),
            format!("{}-01-01", u32::MAX),
        );
        for first in ["2024-00-15", "2024-13-15", &day, &year, "x"] {
            let p = Plan {
                first: first.into(),
                ..good.clone()
            };
            assert!(p.dues().is_empty(), "{first}");
        }
    }

    /// Only the days the household said are days; the others are about then.
    #[test]
    fn a_day_worked_out_is_marked_and_said_as_about_then() {
        let derived = |p: &Plan| p.dues().iter().map(|d| d.derived).collect::<Vec<_>>();
        let p = plan(3, "2024-01-15", None).unwrap();
        assert_eq!(derived(&p), [false, true, true]);
        assert_eq!(derived(&plan(1, "2024-01-15", None).unwrap()), [false]);
        let mut p = plan(3, "2024-01-15", Some("2024-03-15")).unwrap();
        assert_eq!(derived(&p), [false, true, false]);
        let v = |p: &Plan| matched(p, Vec::new()).json();
        assert_eq!(v(&p)["schedule"][1]["derived"], true);
        assert!(v(&p)["schedule"][2].get("derived").is_none());
        let on = "on a payment plan: 0 of 3 paid, 90.00 USD left";
        for (today, rest) in [
            ("2024-01-15", ", next 30.00 on 2024-01-15"),
            (
                "2024-01-16",
                ", next 30.00 about 2024-02-15, no payment seen yet for 2024-01-15",
            ),
            (
                "2024-02-16",
                ", next 30.00 on 2024-03-15, no payment seen yet for 2024-01-15, about 2024-02-15",
            ),
        ] {
            assert_eq!(said(&v(&p), today), format!("{on}{rest}"));
        }
        p.checked = vec!["2024-02-15".into()];
        assert_eq!(
            said(&v(&p), "2024-03-01"),
            format!("{on}, next 30.00 on 2024-03-15, missed: about 2024-02-15, no payment seen yet for 2024-01-15")
        );
    }
}
