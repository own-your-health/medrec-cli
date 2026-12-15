//! Card charges as evidence of what was paid at a visit (0.9.20 and later).
//!
//! `medrec bills cards` reads the household's card transactions from
//! Huishouden Spending (`hh data spending transactions`, schema
//! `huishouden.spending_transactions/1`), keeps the charges of the
//! organizations a person's events are of, and writes them to the person's
//! `marks.json` as `cards`. The bills match them at every views write
//! (`crate::bills`), so a charge follows its visit as the events change.
//! It reads Spending only: nothing is written there.

use std::collections::BTreeSet;
use std::time::Duration;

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
/// The most pages one range of a read may take: 350 transactions each.
const MAX_PAGES: usize = 200;
/// The most one page of `hh`'s may be.
const MAX_PAGE_BYTES: usize = 32 * 1024 * 1024;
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
    /// Of a shop and day another person's events fit too (0.9.20 and
    /// later): whose visit it paid is not known, so it pays none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_person: bool,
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
    /// The days a page said had more transactions than it lists
    /// (`day_cut`): what was kept of them before stays.
    pub cut: BTreeSet<String>,
    /// The days each page says it covers (`from` to `to`): a day of none
    /// was not read, so what was kept of it stays.
    pub spans: Vec<(String, String)>,
}

impl Read {
    /// The days from `since` to `until` no page covers.
    pub fn uncovered(&self, since: &str, until: &str) -> BTreeSet<String> {
        let (Some(a), Some(b)) = (crate::events::day(since), crate::events::day(until)) else {
            return BTreeSet::new();
        };
        (a..=b)
            .map(crate::events::iso)
            .filter(|d| {
                !self
                    .spans
                    .iter()
                    .any(|(f, t)| f.as_str() <= d.as_str() && d.as_str() <= t.as_str())
            })
            .collect()
    }
}

/// Spending's answer, a page of it (`data`, or the whole `{ok, data}`), or
/// a list of either. What is wrong with it is said without its contents;
/// the caller says whose answer it was.
pub fn parse(v: &Value) -> Result<Read, String> {
    let mut out = Read::default();
    let pages: Vec<&Value> = match v.as_array() {
        Some(a) => a.iter().collect(),
        None => vec![v],
    };
    let mut unread = 0;
    for page in pages {
        if page.get("ok") == Some(&Value::Bool(false)) {
            return Err("Spending refused the read".into());
        }
        let data = page.get("data").unwrap_or(page);
        if data.get("schema").and_then(Value::as_str) != Some(SPENDING_SCHEMA) {
            return Err(format!("not a read of {SPENDING_SCHEMA}"));
        }
        match data.get("day_cut") {
            None | Some(Value::Null) => {}
            Some(d) => {
                let d = d.as_str().filter(|d| crate::events::day(d).is_some());
                let d = d.ok_or("a page's day_cut is not a day")?;
                out.cut.insert(d.to_string());
            }
        }
        let day = |k: &str| {
            data.get(k)
                .and_then(Value::as_str)
                .filter(|d| crate::events::day(d).is_some())
                .map(str::to_string)
        };
        if let (Some(f), Some(t)) = (day("from"), day("to")) {
            // A page's `next` names days of its range it does not list: those
            // are covered only by another page that lists them.
            match data.get("next") {
                None | Some(Value::Null) => out.spans.push((f, t)),
                Some(n) => {
                    let at = |k: &str| {
                        n.get(k)
                            .and_then(Value::as_str)
                            .and_then(crate::events::day)
                    };
                    let (a, b) = (crate::events::day(&f), crate::events::day(&t));
                    match (at("from"), at("to"), a, b) {
                        (Some(nf), Some(nt), Some(a), Some(b)) if nf <= nt => {
                            // The page's range less the days `next` names.
                            if a < nf {
                                out.spans
                                    .push((f.clone(), crate::events::iso((nf - 1).min(b))));
                            }
                            if nt < b {
                                out.spans
                                    .push((crate::events::iso((nt + 1).max(a)), t.clone()));
                            }
                        }
                        _ => return Err("a page's next is not a range of days".into()),
                    }
                }
            }
        }
        let txs = data["transactions"]
            .as_array()
            .ok_or("a page has no transactions list")?;
        for t in txs {
            match transaction(t) {
                Some(t) => out.transactions.push(t),
                None => unread += 1,
            }
        }
    }
    if unread > 0 {
        return Err(format!(
            "{unread} transaction(s) do not read (an id, a day and an amount of at most four decimals each)"
        ));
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
/// With them, the refunds of no charge read, which may be of a charge an
/// earlier write kept ([`refund_kept`]), and each refund that cancelled a
/// charge read, with that charge: a write remembers it, so that a later read
/// without the charge does not spend it on another.
pub type Spent = Vec<(String, Charge)>;

pub fn charges(txs: &[Transaction]) -> (Vec<Charge>, Cleaned, Vec<Transaction>, Spent) {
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
    // An alert a settled charge stands for goes first, so no refund is
    // spent on it.
    let settled: Vec<&Transaction> = live.iter().filter(|c| !c.pending).copied().collect();
    live.retain(|c| {
        let replaced = c.pending
            && settled
                .iter()
                .any(|s| shop(s) == shop(c) && (at(s) - at(c)).abs() <= NEAR_DAYS);
        counted.pending_replaced += usize::from(replaced);
        !replaced
    });
    let mut refunds: Vec<&Transaction> = txs
        .iter()
        .filter(|t| t.kind == "refund" || (t.kind == "charge" && t.amount < 0))
        .collect();
    refunds.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    let mut gone: BTreeSet<&str> = BTreeSet::new();
    let mut alone: Vec<Transaction> = Vec::new();
    let mut spent_on: Vec<(String, &Transaction)> = Vec::new();
    for r in refunds {
        let fits = |c: &&&Transaction| {
            !gone.contains(c.id.as_str())
                && shop(c) == shop(r)
                && c.amount == -r.amount
                && c.currency == r.currency
                && at(c) <= at(r)
        };
        // A settled charge before an alert.
        let of = live
            .iter()
            .rev()
            .filter(|c| !c.pending)
            .find(fits)
            .or_else(|| live.iter().rev().find(fits));
        match of {
            Some(c) => {
                gone.insert(c.id.as_str());
                spent_on.push((r.id.clone(), c));
                counted.refunded += 2;
            }
            None => {
                counted.refunds_alone += 1;
                alone.push(r.clone());
            }
        }
    }
    live.retain(|c| !gone.contains(c.id.as_str()));
    let charge = |c: &Transaction| Charge {
        transaction: c.id.clone(),
        merchant: c.merchant.clone(),
        date: c.date.clone(),
        amount: Amount {
            amount: decimal(c.amount),
            currency: c.currency.clone(),
        },
        card_last4: c.last4.clone(),
        pending: c.pending,
        other_person: false,
    };
    let out: Vec<Charge> = live.iter().map(|c| charge(c)).collect();
    let spent: Spent = spent_on.into_iter().map(|(r, c)| (r, charge(c))).collect();
    let mut out = out;
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.transaction.cmp(&b.transaction)));
    (out, counted, alone, spent)
}

/// Each refund of no charge read cancels a charge kept before: the latest of
/// the same shop, amount and currency on or before its day, a settled one
/// before an alert. A refund in `applied` (one a write applied already,
/// for any person) cancels nothing again. Returns each refund it applied,
/// with the transaction of the charge it took away.
pub fn refund_kept(
    kept: &mut Vec<Charge>,
    refunds: &[Transaction],
    applied: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let shop = |m: &str| m.trim().to_lowercase();
    let mut done = Vec::new();
    for r in refunds.iter().filter(|r| !applied.contains(&r.id)) {
        let fits = |c: &Charge| {
            shop(&c.merchant) == shop(&r.merchant)
                && units(&c.amount.amount) == Some(-r.amount)
                && c.amount.currency == r.currency
                && c.date <= r.date
        };
        let of = kept
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, c)| !c.pending)
            .find(|(_, c)| fits(c))
            .or_else(|| kept.iter().enumerate().rev().find(|(_, c)| fits(c)))
            .map(|(i, _)| i);
        if let Some(i) = of {
            let gone = kept.remove(i);
            done.push((r.id.clone(), gone.transaction));
        }
    }
    done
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

/// The charges to keep after a read of `since` to `until`: those it gave,
/// and of those kept before, each dated outside the days read, or on a day
/// Spending cut short (`day_cut`) that the read does not give again.
pub fn merged(
    before: &[Charge],
    read: Vec<Charge>,
    since: &str,
    until: &str,
    cut: &BTreeSet<String>,
) -> Vec<Charge> {
    let given: BTreeSet<String> = read.iter().map(|c| c.transaction.clone()).collect();
    let mut out = read;
    out.extend(
        before
            .iter()
            .filter(|c| {
                let outside = c.date.as_str() < since || c.date.as_str() > until;
                (outside || cut.contains(&c.date)) && !given.contains(&c.transaction)
            })
            .cloned(),
    );
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.transaction.cmp(&b.transaction)));
    out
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
/// person: [`READ_DAYS`] at a time, each range's pages followed to the end,
/// each call bounded by `timeout`. `hh`'s own output stays out: of a
/// failure, only its exit code and its JSON `error` code are read
/// ([`hh_exit`]).
pub fn read_spending(
    since: &str,
    until: &str,
    household: Option<&str>,
    timeout: Duration,
) -> Result<Read, CliError> {
    let (Some(from), Some(to)) = (crate::events::day(since), crate::events::day(until)) else {
        return Err(CliError::Usage(
            "--since and the day it reads to are YYYY-MM-DD".into(),
        ));
    };
    if from > to {
        return Err(CliError::Usage(
            "--since is after the day it reads to".into(),
        ));
    }
    // A stand-in only in a debug build: a stray variable cannot point a
    // shipped binary at another program.
    let program = crate::store::test_hook(TEST_HH).unwrap_or_else(|| HH.into());
    let bad = |m: &str| CliError::Upstream(format!("hh data spending transactions: {m}"));
    let mut pages = Vec::new();
    let mut start = from;
    while start <= to {
        let end = (start + READ_DAYS - 1).min(to);
        let mut range = Some((start, end));
        let mut taken = 0;
        while let Some((a, b)) = range.take() {
            taken += 1;
            if taken > MAX_PAGES {
                return Err(bad(&format!("more than {MAX_PAGES} pages for one range")));
            }
            let (a_s, b_s) = (crate::events::iso(a), crate::events::iso(b));
            let mut args = vec![
                "data",
                "spending",
                "transactions",
                "--from",
                &a_s,
                "--to",
                &b_s,
            ];
            args.push("--json");
            if let Some(h) = household {
                args.extend(["--household", h]);
            }
            let ran = crate::proc::Bounded::new(&program)
                .args(&args)
                .timeout(timeout)
                .max_stdout(MAX_PAGE_BYTES)
                .run()
                .map_err(|e| {
                    if crate::proc::is_timeout(&e) {
                        bad(&format!("no answer within {} s", timeout.as_secs()))
                    } else if matches!(e, CliError::Upstream(_)) {
                        bad("its answer was too large")
                    } else {
                        CliError::Other("hh could not be run: is it installed?".into())
                    }
                })?;
            if ran.code != Some(0) {
                return Err(hh_exit(ran.code, &ran.stdout));
            }
            let page: Value =
                serde_json::from_slice(&ran.stdout).map_err(|_| bad("its answer is not JSON"))?;
            let next = match page.pointer("/data/next") {
                None | Some(Value::Null) => None,
                Some(n) => {
                    let day = |k: &str| {
                        n.get(k)
                            .and_then(Value::as_str)
                            .and_then(crate::events::day)
                    };
                    // The rest is older: within the range and ending before it.
                    match (day("from"), day("to")) {
                        (Some(nf), Some(nt)) if a <= nf && nf <= nt && nt < b => Some((nf, nt)),
                        _ => return Err(bad("a page's next is not a range before it")),
                    }
                }
            };
            pages.push(page);
            range = next;
        }
        start = end + 1;
    }
    parse(&Value::Array(pages)).map_err(|m| bad(&m))
}

/// `hh`'s failure as the family's (`piekstra-cli/1`). hh exits 1 with
/// `{ok: false, error}` on stdout (huishouden/cli#147's codes), and 2 only
/// for a command it does not know or a flag given without its value; only
/// the `error` code of an exit 1 is read, never its words.
fn hh_exit(code: Option<i32>, stdout: &[u8]) -> CliError {
    let what = "hh data spending transactions";
    let error = serde_json::from_slice::<Value>(stdout)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string));
    match (code, error.as_deref()) {
        (Some(1), Some("not_signed_in")) => {
            CliError::Auth(format!("{what}: hh is not signed in; run `hh login`, then try again"))
        }
        (Some(1), Some("denied")) => CliError::Auth(format!(
            "{what}: the household's rules refuse Spending to this sign-in (admins and members only)"
        )),
        (Some(1), Some("no_such_household" | "not_joined")) => CliError::NotFound(format!(
            "{what}: no such household for this sign-in; check --household"
        )),
        (Some(1), Some("no_household")) => CliError::NotFound(format!(
            "{what}: this sign-in is in no household"
        )),
        (Some(1), Some("not_found")) => CliError::NotFound(format!(
            "{what}: nothing by that id or name"
        )),
        (Some(1), Some("ambiguous")) => CliError::Usage(format!(
            "{what}: more than one matches; give an id"
        )),
        (Some(1), Some("same_name")) => CliError::Usage(format!(
            "{what}: two households have that name; give --household its id"
        )),
        (Some(1), Some("invalid_arguments")) => CliError::Usage(format!(
            "{what} refused the days or household it was asked for"
        )),
        (Some(1), Some("unavailable")) => CliError::Upstream(format!(
            "{what}: Spending is not answering; try again later"
        )),
        (Some(1), Some("tool_missing")) | (Some(2), _) => CliError::Usage(format!(
            "{what}: this hh does not have the command; update hh"
        )),
        (Some(1), _) => CliError::Upstream(format!(
            "{what} was refused or failed (exit 1); try again later, or run it in a terminal to see why"
        )),
        (Some(c), _) => CliError::Other(format!("{what} exited {c}; run it in a terminal to see why")),
        (None, _) => CliError::Other(format!("{what} was ended by a signal")),
    }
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
    /// Fit more than one visit or claim, and pay none of them.
    pub conflict: usize,
    /// Of those, the ones another person's events fit too.
    pub other_person: usize,
    /// Each one of a payment plan's (0.12.0 and later), pending or not.
    pub plan: usize,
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
            if r["other_person"] == true {
                m.other_person += 1;
            }
        } else if applied.is_some_and(|a| a.get("plan").is_some()) {
            m.plan += 1;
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

/// What changed of a person's card matches between two builds, both on the
/// person's events as they are now: what the charges kept before pay, and
/// what those of this read would. By charge, the event it pays (or is
/// pending at). A visit moved or gone since the last write changes both
/// alike, so it is not counted here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changed {
    /// Charges that pay a visit now and did not.
    pub gained: usize,
    /// Charges that pay a visit and would pay none: refunded, or no longer
    /// in Spending.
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
        assert_eq!(read.cut.iter().collect::<Vec<_>>(), ["2024-05-21"]);
        let (charges, cleaned, _, _) = charges(&read.transactions);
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
        // No list, or a row that does not read, is no read at all.
        assert!(parse(&json!({"data": {"schema": SPENDING_SCHEMA}})).is_err());
        let odd = json!({"data": {"schema": SPENDING_SCHEMA, "transactions": [
            {"id": "t9", "date": "2024-05-01", "amount": "1.00001"}]}});
        assert!(parse(&odd).unwrap_err().contains("1 transaction"));
        // A refund takes the settled charge, not the alert a statement
        // replaced.
        let txs = |v: Vec<Value>| {
            parse(&json!({"data": {"schema": SPENDING_SCHEMA, "transactions": v}}))
                .unwrap()
                .transactions
        };
        let (kept, _, _, _) = super::charges(&txs(vec![
            tx(
                "s1",
                "2024-06-01",
                "Example Valley Clinic",
                30.0,
                "charge",
                false,
            ),
            tx(
                "a1",
                "2024-06-02",
                "Example Valley Clinic",
                30.0,
                "charge",
                true,
            ),
            tx(
                "r1",
                "2024-06-05",
                "Example Valley Clinic",
                -30.0,
                "refund",
                false,
            ),
        ]));
        assert!(kept.is_empty(), "{kept:?}");
        assert!(parse(&json!({"ok": false})).is_err());
    }

    /// A write keeps what it read, and of what was kept before: a charge
    /// outside the days read, and one on a day Spending cut short that the
    /// read does not give again. One given again is there once; one of an
    /// uncut day read and not given is gone.
    #[test]
    fn a_write_replaces_the_days_it_read_but_a_cut_day() {
        let c = |id: &str, day: &str| Charge {
            transaction: id.into(),
            merchant: "Example Valley Clinic".into(),
            date: day.into(),
            amount: Amount {
                amount: "1.00".into(),
                currency: "USD".into(),
            },
            card_last4: None,
            pending: false,
            other_person: false,
        };
        let before = [
            c("kept-cut", "2024-05-10"),
            c("again-cut", "2024-05-10"),
            c("dropped", "2024-05-12"),
            c("before-range", "2024-04-30"),
            c("after-range", "2024-06-01"),
        ];
        let read = vec![c("again-cut", "2024-05-10"), c("new", "2024-05-15")];
        let cut = BTreeSet::from(["2024-05-10".to_string()]);
        let out = merged(&before, read, "2024-05-01", "2024-05-31", &cut);
        let ids: Vec<&str> = out.iter().map(|c| c.transaction.as_str()).collect();
        assert_eq!(
            ids,
            [
                "before-range",
                "again-cut",
                "kept-cut",
                "new",
                "after-range"
            ]
        );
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
            other_person: false,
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

    /// A first page whose `next` names older days covers only the rest of
    /// its range; a `next` that is not two days fails the read.
    #[test]
    fn a_page_with_next_does_not_cover_the_days_next_names() {
        let page = |next: Value| {
            json!({"schema": SPENDING_SCHEMA, "from": "2026-03-01", "to": "2026-03-31",
                   "next": next, "transactions": []})
        };
        let read = parse(&page(json!({"from": "2026-03-01", "to": "2026-03-15"}))).unwrap();
        let un = read.uncovered("2026-03-01", "2026-03-31");
        assert_eq!(un.len(), 15, "{un:?}");
        assert!(un.contains("2026-03-15") && !un.contains("2026-03-16"));
        // The older page given too: every day is covered.
        let mut older = page(Value::Null);
        older["to"] = json!("2026-03-15");
        let both = parse(&json!([
            page(json!({"from": "2026-03-01", "to": "2026-03-15"})),
            older
        ]))
        .unwrap();
        assert!(both.uncovered("2026-03-01", "2026-03-31").is_empty());
        assert!(parse(&page(json!({"from": "soon"}))).is_err());
    }
}
