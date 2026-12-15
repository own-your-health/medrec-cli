//! `medrec mcp` over a local records folder with synthetic data only
//! (`medrec::testdata`): the tools in process, each answer checked against
//! its output schema and size budget, then the binary itself over stdio as
//! Claude Desktop runs it, which must leave every file of the folder as it
//! was. Offline, on a local folder; the Keychain service is an empty one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use assert_cmd::Command;
use medrec::mcp::{MedrecTools, DOCUMENT, RECORDS, SEARCH, SUMMARY};
use pk_cli_mcp::conformance::{assert_conforms, assert_fits, call};
use serde_json::{json, Value};

struct Env {
    root: PathBuf,
    path: String,
}

impl Env {
    fn new(tag: &str) -> Env {
        let root = std::env::temp_dir().join(format!("medrec-mcp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = medrec::testdata::no_viewer_path(&std::env::var("PATH").unwrap_or_default());
        let e = Env { root, path };
        e.ok(&["profiles", "add", "home"]);
        e
    }

    fn command(&self) -> Command {
        let mut c = Command::cargo_bin("medrec").unwrap();
        c.env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("TZ", "America/New_York")
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("HOME", &self.root)
            .env("PATH", &self.path)
            .env("MEDREC_KEYCHAIN_SERVICE", "piekstra.medrec.hermetic-tests")
            .env("MEDREC_VIEWER", "none")
            .env_remove("MEDREC_DRIVE_PROFILE")
            .env_remove("NO_COLOR");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(with_profile(args)).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let out = self.run(&a);
        assert!(
            out.status.success(),
            "medrec {args:?} exited {:?}: {}{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("one JSON document")
    }

    fn records(&self) -> PathBuf {
        self.root.join("records")
    }

    fn with_provider(&self, stream: &str, tag: &str) -> Env {
        let dir = medrec::testdata::write_provider(&self.root.join(tag), stream);
        Env {
            root: self.root.clone(),
            path: format!("{}:{}", dir.display(), self.path),
        }
    }

    /// The tools over this profile, in process, with this run's code tables
    /// and never the machine's.
    fn tools(&self) -> MedrecTools {
        let file = find(&self.root.join("config"), "config.json").expect("a config file");
        let store = pk_cli_config::ConfigStore::new("medrec").with_override(Some(file));
        let mut cfg = medrec::config::Config::load(&store).unwrap();
        cfg.select(Some("home")).unwrap();
        MedrecTools::new(cfg).with_tables(self.root.join("cache/medrec/tables"))
    }
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

/// Every file under `dir` with its bytes, to show nothing was written.
fn snapshot(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            snapshot(&p, out);
        } else {
            out.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
}

/// A household of two with one provider import, a later second result of
/// the same test, and a note.
fn household(e: &Env) {
    e.ok(&["init", e.records().to_str().unwrap()]);
    e.ok(&[
        "people",
        "add",
        "Alex Testperson",
        "--birth-date",
        "1990-01-01",
    ]);
    e.ok(&[
        "people",
        "add",
        "Robin Testperson",
        "--birth-date",
        "2020-02-02",
        "--guardian",
        "Alex",
    ]);
    let import = [
        "import",
        "--from",
        "fakeprov",
        "--from-profile",
        "adult1",
        "--patient",
        "pat-0001",
        "--person",
        "Robin",
    ];
    e.with_provider(medrec::testdata::STREAM, "provider")
        .ok(&import);
    // The same hemoglobin test again, a month later and lower.
    let later = medrec::testdata::STREAM
        .replace("\"obs-0001\"", "\"obs-0002\"")
        .replace("2026-03-04T09:45:00Z", "2026-04-04T09:45:00Z")
        .replace("\"value\":12.5", "\"value\":11.9");
    assert_ne!(later, medrec::testdata::STREAM);
    e.with_provider(&later, "provider2").ok(&import);
    e.ok(&[
        "note",
        "add",
        "Robin",
        "Fever down after the visit; recheck in two weeks",
        "--date",
        "2026-03-06",
    ]);
}

#[test]
fn the_tools_answer_from_the_folder_within_their_schemas() {
    let e = Env::new("tools");
    household(&e);
    let t = e.tools();
    assert_conforms(&t);

    let r = call(&t, SUMMARY, json!({}));
    let v = assert_fits(&t, SUMMARY, &r);
    assert_eq!(v["people"].as_array().unwrap().len(), 2);
    assert!(v.get("summary").is_none());

    let r = call(&t, SUMMARY, json!({"person": "Robin"}));
    let v = assert_fits(&t, SUMMARY, &r);
    let sections: BTreeMap<&str, &Value> = v["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["section"].as_str().unwrap(), &s["items"]))
        .collect();
    for s in [
        "medications",
        "conditions",
        "allergies",
        "immunizations",
        "latest_results",
        "recent_visits",
        "bills",
    ] {
        assert!(sections.contains_key(s), "no section {s}: {v}");
    }
    let latest = sections["latest_results"].as_array().unwrap();
    assert_eq!(latest.len(), 1, "one test, one line: {v}");
    let detail = latest[0]["detail"].as_str().unwrap();
    assert!(detail.starts_with("11.9 g/dL"), "{detail}");
    assert!(detail.contains("2 results since 2026-03-04"), "{detail}");
    assert_eq!(sections["medications"].as_array().unwrap().len(), 1);

    let r = call(&t, SEARCH, json!({"query": "hemoglobin"}));
    let v = assert_fits(&t, SEARCH, &r);
    assert!(v["returned"].as_u64().unwrap() >= 2, "{v}");

    // One test over time: both results, newest first, with the lab's range.
    let r = call(&t, RECORDS, json!({"kind": "results", "name": "718-7"}));
    let v = assert_fits(&t, RECORDS, &r);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    assert_eq!(items[0]["value"], "11.9");
    assert_eq!(items[1]["value"], "12.5");
    assert_eq!(items[0]["unit"], "g/dL");
    assert!(items[0]["range"].is_string(), "{v}");
    let r = call(&t, RECORDS, json!({"kind": "tests"}));
    let v = assert_fits(&t, RECORDS, &r);
    assert_eq!(v["items"][0]["results"], 2, "{v}");

    // Paging hands back a cursor bound to the filters.
    let r = call(&t, RECORDS, json!({"kind": "timeline", "limit": 2}));
    let v = assert_fits(&t, RECORDS, &r);
    let cursor = v["next_cursor"].as_str().expect("a next page").to_string();
    let r = call(
        &t,
        RECORDS,
        json!({"kind": "timeline", "limit": 2, "cursor": cursor}),
    );
    assert_fits(&t, RECORDS, &r);
    let r = call(&t, RECORDS, json!({"kind": "notes", "cursor": cursor}));
    assert!(
        r.is_error() && r.text().contains("different filters"),
        "{}",
        r.text()
    );

    for kind in [
        "medications",
        "conditions",
        "allergies",
        "immunizations",
        "visits",
        "reports",
        "claims",
        "coverage",
        "notes",
    ] {
        let r = call(&t, RECORDS, json!({"kind": kind}));
        let v = assert_fits(&t, RECORDS, &r);
        assert_eq!(v["returned"], 1, "{kind}: {v}");
    }
    let r = call(
        &t,
        RECORDS,
        json!({"kind": "claims", "response_format": "detailed"}),
    );
    let v = assert_fits(&t, RECORDS, &r);
    assert!(v["items"][0]["fields"].is_object());
    // The member's share once, labelled as medrec's sum: the payer gave
    // no figure of its own.
    let detail = v["items"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("your share"), "{detail}");
    assert!(!detail.contains("member owes"), "{detail}");

    let r = call(&t, RECORDS, json!({"kind": "documents"}));
    let v = assert_fits(&t, RECORDS, &r);
    let docs = v["items"].as_array().unwrap();
    assert!(!docs.is_empty(), "{v}");
    let id = docs[0]["id"].as_str().unwrap();
    let r = call(&t, DOCUMENT, json!({"id": id}));
    let d = assert_fits(&t, DOCUMENT, &r);
    assert_eq!(d["person"], "Robin Testperson");
    assert_eq!(d["first_page"], 1);
    assert_eq!(
        d["text_chars"].as_u64().unwrap() > 0,
        docs[0]["has_text"] == true,
        "{d}"
    );

    // Mistakes are errors naming the fix, never an empty answer.
    let r = call(&t, SUMMARY, json!({"person": "Nobody Atall"}));
    assert!(
        r.is_error() && r.text().starts_with("not_found:"),
        "{}",
        r.text()
    );
    assert!(r.text().contains("medrec_summary"), "{}", r.text());
    let r = call(
        &t,
        RECORDS,
        json!({"kind": "documents", "doc_type": "nope"}),
    );
    assert!(
        r.is_error() && r.text().starts_with("usage:"),
        "{}",
        r.text()
    );
    let r = call(&t, RECORDS, json!({"kind": "results", "since": "March"}));
    assert!(
        r.is_error() && r.text().contains("YYYY-MM-DD"),
        "{}",
        r.text()
    );
    let r = call(&t, DOCUMENT, json!({"id": "d_nosuchdocumentatall"}));
    assert!(
        r.is_error() && r.text().starts_with("not_found:"),
        "{}",
        r.text()
    );
    let r = call(&t, DOCUMENT, json!({"id": id, "page": 99}));
    assert!(
        r.is_error() && r.text().starts_with("usage:"),
        "{}",
        r.text()
    );
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A page of messages says how to narrow it by what that kind takes, and
/// `active` is not one.
#[test]
fn a_page_of_messages_names_no_active() {
    let e = Env::new("messages-page");
    e.ok(&["init", e.records().to_str().unwrap()]);
    e.ok(&[
        "people",
        "add",
        "Robin Testperson",
        "--birth-date",
        "2020-02-02",
    ]);
    e.with_provider(&medrec::testdata::stream_with_messages(), "provider")
        .ok(&[
            "import",
            "--from",
            "fakeprov",
            "--from-profile",
            "adult1",
            "--patient",
            "pat-0001",
            "--person",
            "Robin",
        ]);
    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "messages", "limit": 1}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let hint = v["hint"].as_str().unwrap_or_else(|| panic!("{v}"));
    assert!(
        hint.ends_with("narrow with person, since/until or name."),
        "{hint}"
    );
}

/// A source's own bill is listed with the bills, by its record id, with what
/// is left on it; its statement is not a bill of its own.
#[test]
fn a_sources_bill_is_listed_with_the_bills() {
    let e = Env::new("source-bills");
    e.ok(&["init", e.records().to_str().unwrap()]);
    e.ok(&[
        "people",
        "add",
        "Robin Testperson",
        "--birth-date",
        "2020-02-02",
    ]);
    e.with_provider(&medrec::testdata::stream_with_payments(), "provider")
        .ok(&[
            "import",
            "--from",
            "fakeprov",
            "--from-profile",
            "adult1",
            "--patient",
            "pat-0001",
            "--person",
            "Robin",
        ]);
    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "bills", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let items = v["items"].as_array().unwrap();
    let bills: Vec<&Value> = items.iter().filter(|i| i["kind"] == "bill").collect();
    assert_eq!(bills.len(), 1, "{v}");
    let b = bills[0];
    assert!(b["id"].as_str().unwrap().starts_with("r_"), "{b}");
    assert_eq!(
        (&b["detail"], &b["amount_due"], &b["source"]),
        (
            &json!("bill, 30.00 USD left"),
            &json!("30.00 USD"),
            &json!("Example Health")
        ),
        "{b}"
    );
    assert!(
        !items.iter().any(|i| i["kind"] == "document"),
        "the statement is the bill's paper: {v}"
    );
    // A card charge read from Spending is listed with the bills, by where
    // and when, and never with the card's digits.
    let page = json!({"ok": true, "data": {
        "schema": "huishouden.spending_transactions/1", "from": "2026-03-01", "to": "2026-03-31",
        "complete": true, "next": null, "transactions": [
            {"id": "tx-visit", "date": "2026-03-06", "description": "EXAMPLE HEALTH", "merchant": "Example Health",
             "amount": 99.0, "currency": "USD", "kind": "charge", "card": "Example card", "last4": "0000",
             "source": "statement", "pending": false}]}});
    let file = e.records().parent().unwrap().join("cards.json");
    std::fs::write(&file, page.to_string()).unwrap();
    e.ok(&[
        "bills",
        "cards",
        "--person",
        "Robin",
        "--since",
        "2026-01-01",
        "--transactions",
        file.to_str().unwrap(),
        "--write",
    ]);
    let r = call(&t, RECORDS, json!({"kind": "bills", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let card = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "payment")
        .unwrap_or_else(|| panic!("{v}"))
        .clone();
    assert!(card["id"].as_str().unwrap().starts_with("c_"), "{card}");
    assert_eq!(
        (
            &card["title"],
            &card["detail"],
            &card["source"],
            &card["date"]
        ),
        (
            &json!("Card charge 99.00 USD"),
            &json!("card charge, paid no visit"),
            &json!("Example Health"),
            &json!("2026-03-06")
        ),
        "{card}"
    );
    assert!(!v.to_string().contains("0000"), "{v}");
    // A charge at a private visit is private with it: an answer about the
    // whole household leaves it out, one about Robin has it.
    let list = e.ok(&["bills", "list", "--person", "Robin"]);
    let near = list["cards"][0]["events"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{list}"))
        .to_string();
    let left_out = |v: &Value| {
        v["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["code"] == "private-per-person")
    };
    let open = call(&t, RECORDS, json!({"kind": "bills"}));
    let open = assert_fits(&t, RECORDS, &open).clone();
    // Household-wide, the line is there whether or not anything is private.
    assert!(left_out(&open), "{open}");
    assert!(
        open.to_string().contains(card["id"].as_str().unwrap()),
        "{open}"
    );
    e.ok(&["private", "mark", &near]);
    let everyone = call(&t, RECORDS, json!({"kind": "bills"}));
    let everyone = assert_fits(&t, RECORDS, &everyone).clone();
    assert!(
        !everyone.to_string().contains(card["id"].as_str().unwrap()),
        "{everyone}"
    );
    // Left out, and counted as left out.
    assert!(left_out(&everyone), "{everyone}");
    // A card charge's title is the same for every charge: no name opens a
    // private one in an answer about the whole household.
    for word in ["card", "charge", "Card charge 99.00 USD", "USD"] {
        let v = call(&t, RECORDS, json!({"kind": "bills", "name": word}));
        let v = assert_fits(&t, RECORDS, &v).clone();
        assert!(
            !v.to_string().contains(card["id"].as_str().unwrap()),
            "{word}: {v}"
        );
    }
    let robin = call(&t, RECORDS, json!({"kind": "bills", "person": "Robin"}));
    let robin = assert_fits(&t, RECORDS, &robin).clone();
    assert!(
        robin.to_string().contains(card["id"].as_str().unwrap()),
        "{robin}"
    );
    e.ok(&["private", "reset", &near]);
    // Asked for by its shop.
    let by_shop = call(
        &t,
        RECORDS,
        json!({"kind": "bills", "person": "Robin", "name": "Example Health"}),
    );
    let by_shop = assert_fits(&t, RECORDS, &by_shop).clone();
    assert!(
        by_shop.to_string().contains(card["id"].as_str().unwrap()),
        "{by_shop}"
    );
    // Labels that do not read hold Robin's charges back from the household.
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let robin_dir = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"].as_str().unwrap().starts_with("Robin"))
        .map(|p| e.records().join(p["folder"].as_str().unwrap()))
        .unwrap();
    let state = robin_dir.join("provider-state.json");
    let had = std::fs::read(&state).ok();
    std::fs::write(&state, "{").unwrap();
    let lost = call(&t, RECORDS, json!({"kind": "bills"}));
    let lost = assert_fits(&t, RECORDS, &lost).clone();
    assert!(
        !lost.to_string().contains(card["id"].as_str().unwrap()),
        "{lost}"
    );
    match had {
        Some(b) => std::fs::write(&state, b).unwrap(),
        None => std::fs::remove_file(&state).unwrap(),
    }
    // A charge kept near no event and the same as no payment: nothing judges
    // it, so only an answer about Robin has it.
    let marks = robin_dir.join("marks.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    m["cards"].as_array_mut().unwrap().push(json!({
        "transaction": "tx-alone", "merchant": "Example Nowhere Shop", "date": "2026-03-20",
        "amount": {"amount": "7.00", "currency": "USD"}}));
    std::fs::write(&marks, serde_json::to_vec(&m).unwrap()).unwrap();
    e.ok(&["views", "write"]);
    let mine = call(&t, RECORDS, json!({"kind": "bills", "person": "Robin"}));
    let mine = assert_fits(&t, RECORDS, &mine).clone();
    let alone = mine["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["source"] == "Example Nowhere Shop")
        .unwrap_or_else(|| panic!("{mine}"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let all = call(&t, RECORDS, json!({"kind": "bills"}));
    let all = assert_fits(&t, RECORDS, &all).clone();
    assert!(!all.to_string().contains(&alone), "{all}");
    assert!(left_out(&all), "{all}");
    let named = call(&t, RECORDS, json!({"kind": "bills", "name": "charge"}));
    let named = assert_fits(&t, RECORDS, &named).clone();
    assert!(!named.to_string().contains(&alone), "{named}");
    assert!(
        all.to_string().contains(card["id"].as_str().unwrap()),
        "{all}"
    );
    // The summary lists the bill by what it says is owed, not its statement.
    let r = call(&t, SUMMARY, json!({"person": "Robin"}));
    let v = assert_fits(&t, SUMMARY, &r).clone();
    let section = v["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == "bills")
        .unwrap_or_else(|| panic!("{v}"))
        .clone();
    let due = section["items"].as_array().unwrap();
    assert_eq!(due.len(), 1, "{section}");
    // Under its statement's id, which `medrec_document` opens.
    assert_eq!(
        (&due[0]["detail"], &due[0]["source"]),
        (&json!("30.00 USD due"), &json!("Example Health")),
        "{section}"
    );
    assert!(
        due[0]["id"].as_str().unwrap().starts_with("d_"),
        "{section}"
    );
}

#[test]
fn events_answer_what_happened_with_each_members_title_and_date() {
    let e = Env::new("events");
    household(&e);
    // Alex's records are the invented parent's (tests/fixtures/events).
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events");
    for (from, to) in [
        ("parent.index.json", "index.json"),
        ("parent.text.json", "text.json"),
    ] {
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(fixtures.join(from)).unwrap()).unwrap();
        v["person"] = alex["id"].clone();
        std::fs::write(
            e.records().join(alex["folder"].as_str().unwrap()).join(to),
            serde_json::to_vec(&v).unwrap(),
        )
        .unwrap();
    }
    let t = e.tools();
    assert_conforms(&t);

    let ev = |args: Value| {
        let mut a = args;
        a["kind"] = json!("events");
        let r = call(&t, RECORDS, a);
        assert_fits(&t, RECORDS, &r).clone()
    };
    let v = ev(json!({"person": "Alex"}));
    let items = v["items"].as_array().unwrap();
    let er = items
        .iter()
        .find(|i| i["kind"] == "er")
        .expect("the ER visit");
    assert_eq!(
        (&er["you_owe"], &er["date"], &er["end"], &er["status"]),
        (
            &json!("161.00 USD"),
            &json!("2024-10-08"),
            &Value::Null,
            &json!("complete")
        ),
        "{er}"
    );
    assert_eq!(er["source"], "Sample Valley Hospital", "{er}");
    assert!(er.get("fields").is_none(), "concise leaves the members out");
    let starts: Vec<&str> = items.iter().map(|i| i["date"].as_str().unwrap()).collect();
    assert!(starts.windows(2).all(|w| w[0] >= w[1]), "newest first");
    // What is still expected, and a grouping that is not sure, in words.
    assert!(
        items.iter().any(|i| i["status"] == "waiting"
            && i["detail"]
                .as_str()
                .unwrap_or("")
                .contains("still expected:")),
        "{v}"
    );
    assert!(
        items.iter().any(|i| i["detail"]
            .as_str()
            .unwrap_or("")
            .contains("grouping unsure")),
        "{v}"
    );

    // Words of the event; dates that overlap its days.
    let v = ev(json!({"name": "amlodipine"}));
    assert_eq!(v["returned"], 1, "{v}");
    assert_eq!(v["items"][0]["kind"], "fill", "{v}");
    let v = ev(json!({"since": "2022-03-04", "until": "2022-03-04"}));
    assert_eq!(
        v["items"][0]["source"], "Example Harbor Hospital",
        "an event spanning the day: {v}"
    );

    // One event in full: its money and members, each with its title and
    // date, from events.json alone.
    let v = ev(json!({"id": er["id"]}));
    assert_eq!(v["returned"], 1, "{v}");
    let f = &v["items"][0]["fields"];
    assert_eq!(f["money"]["discount"], "1625.00", "{f}");
    assert_eq!(f["confidence"], "sure", "{f}");
    let members = f["members"].as_array().unwrap();
    assert!(members.len() >= 4, "{f}");
    assert!(
        members
            .iter()
            .all(|m| m["title"].is_string() && m["date"].is_string()),
        "{f}"
    );

    // Mistakes are errors naming the fix.
    for (args, want) in [
        (
            json!({"kind": "events", "id": er["id"], "person": "Alex"}),
            "usage:",
        ),
        (
            json!({"kind": "events", "id": "x_notaneventatall"}),
            "usage:",
        ),
        (json!({"kind": "claims", "id": er["id"]}), "usage:"),
        (
            json!({"kind": "events", "id": "e_aaaaaaaaaaaaaaaaaaaa"}),
            "not_found:",
        ),
        (
            json!({"kind": "events", "person": "Nobody Atall"}),
            "not_found:",
        ),
    ] {
        let r = call(&t, RECORDS, args.clone());
        assert!(
            r.is_error() && r.text().starts_with(want),
            "{args}: {}",
            r.text()
        );
    }

    // A bill past its due date says so until it is paid, then what is left
    // once something is paid, and that it is paid.
    let bill = "d_hearingbillaaaaaaaaa";
    let detail = || -> String {
        let r = call(&t, RECORDS, json!({"kind": "bills", "person": "Alex"}));
        let v = assert_fits(&t, RECORDS, &r).clone();
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == bill)
            .unwrap_or_else(|| panic!("no {bill}: {v}"))["detail"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let summary_bills = || -> Vec<String> {
        let r = call(&t, SUMMARY, json!({"person": "Alex"}));
        let v = assert_fits(&t, SUMMARY, &r).clone();
        v["summary"]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["section"] == "bills")
            .map(|s| {
                s["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(detail(), "Bill, past due");
    assert!(
        summary_bills().iter().any(|b| b == bill),
        "{:?}",
        summary_bills()
    );
    e.ok(&[
        "bills",
        "paid",
        bill,
        "--on",
        "2026-03-20",
        "--amount",
        "30.00",
    ]);
    assert_eq!(detail(), "Bill, past due, 20.00 left");
    e.ok(&[
        "bills",
        "paid",
        bill,
        "--on",
        "2026-03-25",
        "--amount",
        "20.00",
    ]);
    assert_eq!(detail(), "Bill, paid", "a settled bill is never past due");
    assert!(
        !summary_bills().iter().any(|b| b == bill),
        "a settled bill is not one to pay: {:?}",
        summary_bills()
    );
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A letter only a private record links, and studies by their report, stay
/// out of household-wide answers; an unreported study does too.
#[test]
fn linked_letters_and_studies_follow_what_is_private() {
    let e = Env::new("private-links");
    household(&e);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/private");
    let mut v: Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures.join("adult.index.json")).unwrap())
            .unwrap();
    v["person"] = alex["id"].clone();
    // A letter in no event, linked by the smoking record alone.
    let mut letter = v["documents"][0].clone();
    letter["id"] = json!("d_linkedletteraaaaaaaa");
    letter["title"] = json!("Zebrafish letter");
    letter.as_object_mut().unwrap().remove("organization");
    v["documents"].as_array_mut().unwrap().push(letter);
    let smoking = v["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == "r_smokingaaaaaaaaaaaaa")
        .unwrap();
    smoking["documents"] = json!(["d_linkedletteraaaaaaaa"]);
    let study = |id: &str, title: &str, report: Option<&str>| {
        let mut s = json!({"id": id, "study_uid": id, "path": format!("Imaging/{id}/"),
            "date": "2026-10-30", "description": title, "body_part": "kneecap", "series": [], "instances": 0, "size": 0,
            "filed_at": "2026-11-20T10:00:00Z", "provenance": []});
        if let Some(r) = report {
            s["report"] = json!(r);
        }
        s
    };
    v["studies"] = json!([
        study(
            "m_privateaaaaaaaaaaaaa",
            "Quokka picture",
            Some("d_linkedletteraaaaaaaa")
        ),
        study(
            "m_openaaaaaaaaaaaaaaaa",
            "Wombat picture",
            Some("d_headsummaryaaaaaaaaa")
        ),
        study("m_unreportedaaaaaaaaaa", "Numbat picture", None),
    ]);
    std::fs::write(
        e.records()
            .join(alex["folder"].as_str().unwrap())
            .join("index.json"),
        serde_json::to_vec(&v).unwrap(),
    )
    .unwrap();
    std::fs::write(
        e.records()
            .join(alex["folder"].as_str().unwrap())
            .join("text.json"),
        serde_json::to_vec(&json!({"schema": "medrec-text/v1", "person": alex["id"],
            "texts": {"d_linkedletteraaaaaaaa": "kneecap notes"}}))
        .unwrap(),
    )
    .unwrap();
    let t = e.tools();
    let ask = |args: Value| {
        let r = call(&t, SEARCH, args);
        assert!(!r.is_error(), "{}", r.text());
        assert_fits(&t, SEARCH, &r).clone()
    };
    let found = |v: &Value, id: &str| -> Option<Value> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
    };
    let left_out = |v: &Value| {
        v["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["code"] == "private-per-person")
    };
    for (word, id, held) in [
        ("zebrafish", "d_linkedletteraaaaaaaa", true),
        ("quokka", "m_privateaaaaaaaaaaaaa", true),
        ("numbat", "m_unreportedaaaaaaaaaa", true),
        ("wombat", "m_openaaaaaaaaaaaaaaaa", false),
    ] {
        // Not named, household-wide.
        let v = ask(json!({"query": "kneecap"}));
        assert_eq!(found(&v, id).is_none(), held, "{id}: {v}");
        // About the person, all of it.
        let v = ask(json!({"query": word, "person": "Alex"}));
        let i = found(&v, id).unwrap_or_else(|| panic!("no {id}: {v}"));
        let marked = i.get("private").is_some();
        assert_eq!(marked, matches!(word, "zebrafish" | "quokka"), "{id}: {i}");
        // Named: included.
        assert!(found(&ask(json!({"query": word})), id).is_some(), "{id}");
    }
    let v = ask(json!({"query": "kneecap"}));
    assert!(left_out(&v), "{v}");
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// One JSON-RPC exchange over the server's stdio: send `msg`, and for a
/// request, read lines until its answer.
#[test]
fn private_items_stay_out_of_household_wide_answers_unless_asked_about() {
    let e = Env::new("private");
    household(&e);
    // Alex's records are the invented adult's (tests/fixtures/private).
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/private");
    for (from, to) in [
        ("adult.index.json", "index.json"),
        ("adult.text.json", "text.json"),
    ] {
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(fixtures.join(from)).unwrap()).unwrap();
        v["person"] = alex["id"].clone();
        std::fs::write(
            e.records().join(alex["folder"].as_str().unwrap()).join(to),
            serde_json::to_vec(&v).unwrap(),
        )
        .unwrap();
    }
    let (smoking, varenicline, letter) = (
        "r_smokingaaaaaaaaaaaaa",
        "r_vareniclineaaaaaaaaa",
        "d_quitnoticeaaaaaaaaaa",
    );
    let t = e.tools();
    let ask = |tool: &str, args: Value| {
        let r = call(&t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        assert_fits(&t, tool, &r).clone()
    };
    let ids = |v: &Value| -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap_or("").to_string())
            .collect()
    };
    let left_out = |v: &Value| -> Option<String> {
        v["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["code"] == "private-per-person")
            .map(|w| w["message"].as_str().unwrap().to_string())
    };
    let item = |v: &Value, id: &str| -> Value {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("no {id}: {v}"))
            .clone()
    };

    // Household-wide: left out, and the warning never says how many.
    let v = ask(RECORDS, json!({"kind": "conditions"}));
    assert!(!ids(&v).contains(&smoking.to_string()), "{v}");
    assert!(
        ids(&v).contains(&"r_migraineaaaaaaaaaaaa".to_string()),
        "{v}"
    );
    let warn = left_out(&v).expect("a private-per-person warning");
    assert_eq!(
        warn,
        "Private items show only in their person's own answers."
    );
    let v = ask(RECORDS, json!({"kind": "medications", "name": "tablet"}));
    assert!(
        !ids(&v).contains(&varenicline.to_string()),
        "a form names no medicine: {v}"
    );
    assert!(left_out(&v).is_some(), "{v}");
    let v = ask(RECORDS, json!({"kind": "events"}));
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["source"] != "Example Recovery Center"),
        "{v}"
    );
    assert!(left_out(&v).is_some(), "{v}");
    let v = ask(SEARCH, json!({"query": "cedar"}));
    assert!(!ids(&v).contains(&letter.to_string()), "{v}");
    assert!(left_out(&v).is_some(), "{v}");
    let v = ask(SEARCH, json!({"query": "diary"}));
    // Nothing private matched, and the answer says the same.
    assert_eq!(
        left_out(&v).as_deref(),
        Some("Private items show only in their person's own answers."),
        "{v}"
    );

    // Every page carries the line once, the same on each.
    let (mut pages, mut cursor) = (0, None::<String>);
    loop {
        let mut args = json!({"kind": "timeline", "limit": 2});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let v = ask(RECORDS, args);
        let lines = v["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["code"] == "private-per-person")
            .count();
        assert_eq!(lines, 1, "{v}");
        assert_eq!(
            left_out(&v).as_deref(),
            Some("Private items show only in their person's own answers."),
            "{v}"
        );
        pages += 1;
        match v["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
    }
    assert!(pages > 1);

    // About the person, or naming the item: in, and marked.
    let v = ask(RECORDS, json!({"kind": "conditions", "person": "Alex"}));
    assert_eq!(item(&v, smoking)["private"], "substance_use");
    assert!(item(&v, "r_migraineaaaaaaaaaaaa").get("private").is_none());
    assert!(left_out(&v).is_none(), "{v}");
    let v = ask(
        RECORDS,
        json!({"kind": "medications", "name": "varenicline"}),
    );
    assert_eq!(item(&v, varenicline)["private"], "substance_use");
    let v = ask(SEARCH, json!({"query": "varenicline"}));
    assert_eq!(item(&v, varenicline)["private"], "substance_use");
    let v = ask(SEARCH, json!({"query": "cedar", "person": "Alex"}));
    assert_eq!(item(&v, letter)["private"], "substance_use");
    let v = ask(RECORDS, json!({"kind": "events", "name": "recovery"}));
    let ev = &v["items"][0];
    assert_eq!(
        (&ev["source"], &ev["private"]),
        (&json!("Example Recovery Center"), &json!("substance_use")),
        "{v}"
    );
    let v = ask(DOCUMENT, json!({"id": letter}));
    assert_eq!(v["private"], "substance_use");
    let v = ask(DOCUMENT, json!({"id": "d_headsummaryaaaaaaaaa"}));
    assert!(v.get("private").is_none(), "{v}");
    let v = ask(SUMMARY, json!({"person": "Alex"}));
    let lines: Vec<&Value> = v["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["items"].as_array().unwrap())
        .collect();
    let marked: Vec<&str> = lines
        .iter()
        .filter(|l| l["private"] == "substance_use")
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        marked,
        vec![
            varenicline,
            smoking,
            "r_screenaaaaaaaaaaaaaa",
            "r_quitvisitaaaaaaaaaaa"
        ],
        "{v}"
    );
    assert!(lines.iter().filter(|l| l.get("private").is_none()).count() >= 3);

    // A series of tests holding one private result is private: a
    // household-wide answer leaves the whole series out and counts it once,
    // even when its latest result is not the private one.
    let folder = e.records().join(alex["folder"].as_str().unwrap());
    let mut idx: Value =
        serde_json::from_slice(&std::fs::read(folder.join("index.json")).unwrap()).unwrap();
    let mut earlier = idx["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "r_magnesiumaaaaaaaaaaa")
        .unwrap()
        .clone();
    earlier["id"] = json!("r_magnesiumearlieraaaa");
    earlier["key"] = json!("result|magnesium|2024-09-10");
    earlier["date"] = json!("2024-09-10T15:10:00Z");
    idx["records"].as_array_mut().unwrap().push(earlier);
    std::fs::write(folder.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap();
    let series = |v: &Value| -> Option<Value> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["title"] == "Magnesium")
            .cloned()
    };
    let v = ask(RECORDS, json!({"kind": "tests"}));
    assert_eq!(series(&v).unwrap()["results"], 2, "{v}");
    let held = v["warnings"].clone();
    std::fs::write(
        folder.join("marks.json"),
        serde_json::to_vec(&json!({
            "schema": "medrec-marks/v1", "person": alex["id"], "payments": [],
            "private": [{"id": "o_magnesiummarkaaaaaaa", "item": "r_magnesiumearlieraaaa",
                         "private": true, "at": "2026-11-20T10:00:00Z"}]}))
        .unwrap(),
    )
    .unwrap();
    let v = ask(RECORDS, json!({"kind": "tests"}));
    assert!(series(&v).is_none(), "{v}");
    // The warnings say the same: nothing tells that one more is held back.
    assert_eq!(v["warnings"], held, "{v}");
    // About Alex, the series is there, marked with its private result's
    // area.
    let v = ask(RECORDS, json!({"kind": "tests", "person": "Alex"}));
    let s = series(&v).expect("Alex's own answer holds the series");
    assert_eq!(
        (&s["results"], &s["private"]),
        (&json!(2), &json!("household")),
        "{v}"
    );
    // Naming the test includes it too.
    let v = ask(RECORDS, json!({"kind": "tests", "name": "magnesium"}));
    assert!(series(&v).is_some(), "{v}");
    std::fs::remove_file(folder.join("marks.json")).unwrap();

    // A marks.json that does not read: any of Alex's items may be one the
    // household marked, so a household-wide answer holds them all back.
    std::fs::write(
        e.records()
            .join(alex["folder"].as_str().unwrap())
            .join("marks.json"),
        b"{not json",
    )
    .unwrap();
    let v = ask(RECORDS, json!({"kind": "conditions"}));
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["person"] != "Alex Testperson"),
        "{v}"
    );
    assert_eq!(
        left_out(&v).as_deref(),
        Some("Private items show only in their person's own answers."),
        "{v}"
    );
    let unreadable: Vec<&Value> = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "private-marks-unreadable")
        .collect();
    assert_eq!(unreadable.len(), 1, "{v}");
    let v = ask(RECORDS, json!({"kind": "conditions", "person": "Alex"}));
    assert_eq!(item(&v, smoking)["private"], "substance_use");
    assert!(item(&v, "r_migraineaaaaaaaaaaaa").get("private").is_none());

    // A second Alex Testperson, born another day, whose marks read: only
    // the first one's records and events are held back.
    e.ok(&[
        "people",
        "add",
        "Alex Testperson",
        "--birth-date",
        "1985-05-05",
    ]);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let other = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson" && p["id"] != alex["id"])
        .unwrap()
        .clone();
    let mut v: Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events/portal.index.json"),
        )
        .unwrap(),
    )
    .unwrap();
    v["person"] = other["id"].clone();
    std::fs::write(
        e.records()
            .join(other["folder"].as_str().unwrap())
            .join("index.json"),
        serde_json::to_vec(&v).unwrap(),
    )
    .unwrap();
    let v = ask(RECORDS, json!({"kind": "medications"}));
    assert!(
        ids(&v).contains(&"r_inhaleraaaaaaaaaaaaa".to_string()),
        "{v}"
    );
    assert!(
        !ids(&v).contains(&"r_sumatriptanaaaaaaaaa".to_string()),
        "{v}"
    );
    let v = ask(RECORDS, json!({"kind": "events"}));
    let shown: Vec<&Value> = v["items"].as_array().unwrap().iter().collect();
    assert!(
        shown.iter().any(|i| i["source"] == "Example Pharmacy"),
        "the other Alex's fills: {v}"
    );
    assert!(
        shown
            .iter()
            .all(|i| i["source"] != "Sample Headache Clinic"),
        "the first Alex's events are held back: {v}"
    );
    let warned = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "private-marks-unreadable")
        .count();
    assert_eq!(warned, 1, "{v}");
}

/// The folder with Alex's records those of tests/fixtures/standing, at its
/// places.
fn standing_household(e: &Env) {
    fixture_household(e, "standing", &["index.json"]);
}

/// The folder with these files of a fixture as Alex's, at the places of
/// tests/fixtures/standing. Alex's folder.
fn fixture_household(e: &Env, fixture: &str, files: &[&str]) -> PathBuf {
    household(e);
    let read = |p: &Path| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let path = e.records().join("household.json");
    let mut h = read(&path);
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    for s in read(&fixtures.join("standing/household.json"))["sources"]
        .as_array()
        .unwrap()
    {
        let mut s = s.clone();
        s["person"] = alex["id"].clone();
        h["sources"].as_array_mut().unwrap().push(s);
    }
    std::fs::write(&path, serde_json::to_vec(&h).unwrap()).unwrap();
    let dir = e.records().join(alex["folder"].as_str().unwrap());
    for f in files {
        let mut v = read(&fixtures.join(fixture).join(f));
        v["person"] = alex["id"].clone();
        std::fs::write(dir.join(f), serde_json::to_vec(&v).unwrap()).unwrap();
    }
    dir
}

fn h_id(e: &Env, name: &str) -> String {
    let h = std::fs::read(e.records().join("household.json")).unwrap();
    let h: Value = serde_json::from_slice(&h).unwrap();
    let mut people = h["people"].as_array().unwrap().iter();
    let found = people.find(|p| p["name"] == name).unwrap();
    found["id"].as_str().unwrap().to_string()
}

const ERRORS: &[&str] = &["index.json", "marks.json", "overrides.json"];
const SKIN_VISIT: &str = "r_skinvisitaaaaaaaaaaa";
const SKIN_BILL: &str = "d_skinbillaaaaaaaaaaaa";
const EYE_BILL: &str = "d_eyebillaaaaaaaaaaaaa";
const LETTER: &str = "d_letteraaaaaaaaaaaaaa";
const EAST: &str = "Sample Clinic East: entered-in-error (read 2024-07-03)";
const NORTH: &str = "Example Health: current (read 2024-07-02)";

/// A page without what is entered in error says how many it leaves out, of
/// those the answer could show; each is there when asked for by its id.
#[test]
fn what_is_entered_in_error_is_counted_and_opened_by_its_id() {
    let e = Env::new("errors");
    let dir = fixture_household(&e, "errors", ERRORS);
    let t = e.tools();
    let ask = |tool: &str, args: Value| {
        let r = call(&t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        assert_fits(&t, tool, &r).clone()
    };
    let ids = |v: &Value| -> Vec<String> {
        let items = v["items"].as_array().unwrap().iter();
        items
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    };
    let warned = |v: &Value, code: &str| -> Option<String> {
        let w = v["warnings"].as_array().into_iter().flatten();
        let found = w.into_iter().find(|w| w["code"] == code)?;
        Some(found["message"].as_str().unwrap().to_string())
    };
    let item = |v: &Value, id: &str| -> Value {
        let mut items = v["items"].as_array().unwrap().iter();
        items.find(|i| i["id"] == id).unwrap().clone()
    };
    let hidden = [SKIN_BILL, LETTER, "d_footbillaaaaaaaaaaaa"];

    // Of the household, a private one is not counted; of the person, it is.
    for (person, errors, bills, events) in [
        (
            None,
            "2 entered in error, not shown",
            "1 bill entered in error, with a payment you marked",
            "3 entered in error, not shown",
        ),
        (
            Some("Alex"),
            "3 entered in error, not shown",
            "2 bills entered in error, 1 with a payment you marked",
            "4 entered in error, not shown",
        ),
    ] {
        let of = |kind: &str| {
            let mut args = json!({"kind": kind});
            if let Some(p) = person {
                args["person"] = p.into();
            }
            ask(RECORDS, args)
        };
        for (kind, line) in [("documents", errors), ("bills", bills), ("events", events)] {
            let v = of(kind);
            assert!(!ids(&v).iter().any(|i| hidden.contains(&i.as_str())), "{v}");
            assert_eq!(
                warned(&v, "entered-in-error").as_deref(),
                Some(line),
                "{kind} {person:?}"
            );
            let private = warned(&v, "private-per-person").is_some();
            assert_eq!(private, person.is_none(), "{kind}");
        }
        let v = of("bills");
        let bill = item(&v, EYE_BILL);
        assert_eq!(bill["standing"], "sources differ");
        assert_eq!(bill["says"], json!(format!("{NORTH}; {EAST}")));
        // The visit keeps its event, which says what it lost.
        let v = of("events");
        let visits = v["items"].as_array().unwrap().iter();
        let visits: Vec<&Value> = visits
            .filter(|i| i["person"] == "Alex Testperson" && i["kind"] == "office")
            .collect();
        assert_eq!(visits.len(), 1, "{v}");
        assert_eq!(visits[0]["you_owe"], "40.00 USD");
        let detail = visits[0]["detail"].as_str().unwrap();
        assert!(
            detail.ends_with("2 entered in error, not shown"),
            "{detail}"
        );
    }
    let v = ask(RECORDS, json!({"kind": "results", "person": "Alex"}));
    let differs = item(&v, "r_leveldiffersaaaaaaaa");
    assert_eq!(differs["standing"], "sources differ");
    assert_eq!(differs["status"], "final");
    assert_eq!(
        warned(&v, "entered-in-error").unwrap(),
        "1 entered in error, not shown"
    );
    // A fill, which has no standing of its own, too.
    for args in [
        json!({"kind": "medications", "person": "Alex"}),
        json!({"kind": "medications"}),
    ] {
        let fill = item(&ask(RECORDS, args), "r_filldiffersaaaaaaaaa");
        assert_eq!(fill["standing"], "sources differ");
        let completed = NORTH.replace("current", "completed");
        assert_eq!(fill["says"], json!(format!("{completed}; {EAST}")));
        assert_eq!(fill["status"], "completed");
    }
    let v = ask(SEARCH, json!({"query": "example letter"}));
    assert_eq!(ids(&v), Vec::<String>::new());
    assert_eq!(
        warned(&v, "entered-in-error").unwrap(),
        "1 entered in error, not shown"
    );

    // The summary of the person says the same of each section.
    let v = ask(SUMMARY, json!({"person": "Alex"}));
    let note = |section: &str| {
        let sections = v["summary"]["sections"].as_array().unwrap();
        let of = sections.iter().find(|s| s["section"] == section);
        of.unwrap()["note"].as_str().unwrap_or_default().to_string()
    };
    for section in ["immunizations", "latest_results", "recent_visits"] {
        assert_eq!(note(section), "1 entered in error, not shown", "{section}");
    }
    assert_eq!(
        note("bills"),
        "2 bills entered in error, 1 with a payment you marked"
    );

    // Opened by its id, one says what each source says and what is kept.
    let hint = |id: &str| {
        let v = ask(DOCUMENT, json!({"id": id}));
        v["hint"].as_str().unwrap().to_string()
    };
    let out = format!("Entered in error ({EAST}): it is in no list, event, bill or total.");
    assert!(hint(SKIN_BILL).starts_with(&format!(
        "{out} Kept and not applied: 1 payment on it. No text"
    )));
    assert!(hint(LETTER).starts_with(&format!(
        "{out} Kept and not applied: 1 decision about its event, 1 correction of a provider it \
         names. No text"
    )));
    assert!(hint("d_footbillaaaaaaaaaaaa").starts_with(&format!("{out} No text")));
    let differ = format!("Its sources differ ({NORTH}; {EAST}). No text");
    assert!(hint(EYE_BILL).starts_with(&differ), "{}", hint(EYE_BILL));
    let events = e.ok(&["events", "list", "--person", "Alex"]);
    // The fill, and the visit.
    assert_eq!(events["items"].as_array().unwrap().len(), 2);
    let visit = events["items"][1]["id"].as_str().unwrap().to_string();
    let v = ask(RECORDS, json!({"kind": "events", "id": visit}));
    let fields = &v["items"][0]["fields"];
    assert_eq!(fields["in_error"], json!([LETTER, SKIN_BILL]));
    assert_eq!(fields["not_applied"][0]["id"], "o_togetheraaaaaaaaaaaa");
    // A private one of an open event is not named where no person is, nor what
    // was decided of it; a private event is shown whole.
    e.ok(&["private", "mark", LETTER]);
    let place = events["items"][1]["place"].as_str().unwrap().to_string();
    let of = |v: &Value| v["items"][0]["fields"].clone();
    let some = of(&ask(RECORDS, json!({"kind": "events", "id": visit})));
    assert_eq!(some["in_error"], json!([SKIN_BILL]));
    assert!(!some.to_string().contains(LETTER), "{some}");
    assert!(some.get("not_applied").is_none(), "{some}");
    e.ok(&["private", "mark", &visit]);
    let named = json!({"kind": "events", "name": place, "response_format": "detailed"});
    for args in [json!({"kind": "events", "id": visit}), named] {
        let v = ask(RECORDS, args);
        let whole = &item(&v, &visit)["fields"];
        assert_eq!(whole["in_error"], json!([LETTER, SKIN_BILL]), "{v}");
        assert_eq!(whole["not_applied"][0]["id"], "o_togetheraaaaaaaaaaaa");
    }
    e.ok(&["private", "reset", &visit]);
    e.ok(&["private", "reset", LETTER]);
    let views: Value = {
        e.ok(&["views", "write"]);
        let pid = h_id(&e, "Alex Testperson");
        let dir = e.records().join("views").join(pid);
        let file = std::fs::read_dir(dir).unwrap().find_map(|f| {
            let f = f.unwrap().path();
            let name = f.file_name()?.to_string_lossy().into_owned();
            name.starts_with("events.").then_some(f)
        });
        serde_json::from_slice(&std::fs::read(file.unwrap()).unwrap()).unwrap()
    };
    let lost = views["events_in_error"].as_array().unwrap();
    assert_eq!(lost.len(), 4);
    for l in lost {
        let v = ask(RECORDS, json!({"kind": "events", "id": l["id"]}));
        assert_eq!(v["items"][0]["standing"], "entered in error");
        assert_eq!(warned(&v, "entered-in-error"), None);
    }

    // Back as it was once its source no longer says so.
    let path = dir.join("index.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("entered-in-error", "current")).unwrap();
    for kind in ["documents", "bills", "events", "results"] {
        let v = ask(RECORDS, json!({"kind": kind, "person": "Alex"}));
        assert_eq!(warned(&v, "entered-in-error"), None, "{kind}");
    }
    let v = ask(RECORDS, json!({"kind": "bills", "person": "Alex"}));
    let detail = item(&v, SKIN_BILL)["detail"].to_string();
    assert!(detail.contains("25.00 left"), "{detail}");
    let v = ask(RECORDS, json!({"kind": "events", "id": visit}));
    let members = v["items"][0]["fields"]["members"].to_string();
    assert!(members.contains(LETTER), "{members}");
}

/// A page of bills counts bills, whether or not one was paid.
#[test]
fn a_page_of_bills_entered_in_error_counts_bills() {
    let e = Env::new("errors-bills");
    let dir = fixture_household(&e, "errors", ERRORS);
    let marks = dir.join("marks.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    v["payments"] = json!([]);
    std::fs::write(&marks, serde_json::to_vec(&v).unwrap()).unwrap();
    let t = e.tools();
    for (args, line) in [
        (
            json!({"kind": "bills"}),
            "1 bill entered in error, not shown",
        ),
        (
            json!({"kind": "bills", "person": "Alex"}),
            "2 bills entered in error, not shown",
        ),
        (
            json!({"kind": "documents", "person": "Alex"}),
            "3 entered in error, not shown",
        ),
    ] {
        let r = call(&t, RECORDS, args.clone());
        let v = assert_fits(&t, RECORDS, &r);
        let mut of = v["warnings"].as_array().unwrap().iter();
        let said = of.find(|w| w["code"] == "entered-in-error").unwrap();
        assert_eq!(said["message"], line, "{args}");
    }
}

/// The commands say the same, and what the household decided of what is in
/// error is kept, not applied and said so.
#[test]
fn the_commands_count_what_is_entered_in_error_and_keep_what_was_decided() {
    let e = Env::new("errors-cmd");
    let dir = fixture_household(&e, "errors", ERRORS);
    let notes = |v: &Value| -> Vec<String> {
        let n = v["notes"].as_array().into_iter().flatten();
        n.map(|n| n.as_str().unwrap().to_string()).collect()
    };
    for (args, line) in [
        (
            vec!["documents", "list", "--person", "Alex"],
            "3 entered in error, not shown",
        ),
        (
            vec!["events", "list", "--person", "Alex"],
            "4 entered in error, not shown",
        ),
        (
            vec!["bills", "list", "--person", "Alex"],
            "2 bills entered in error, 1 with a payment you marked",
        ),
        (
            vec!["private", "list", "--person", "Alex"],
            "2 entered in error, not shown",
        ),
        (
            vec!["bills", "list"],
            "Alex Testperson: 2 bills entered in error, 1 with a payment you marked",
        ),
    ] {
        let v = e.ok(&args);
        assert_eq!(notes(&v), [line], "{args:?}");
        for i in v["items"].as_array().unwrap() {
            let of = ["id", "document", "item"].map(|k| i[k].as_str().unwrap_or_default());
            assert!(!of.contains(&SKIN_BILL) && !of.contains(&LETTER), "{i}");
        }
        let out = e.run(&args);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(line), "{args:?}: {said}");
    }
    let v = e.ok(&["bills", "list", "--person", "Alex"]);
    let calls = v["worth_a_call"].as_array().unwrap();
    assert!(calls.iter().all(|c| c["bill"] != SKIN_BILL), "{v}");
    let v = e.ok(&["documents", "list", "--person", "Alex"]);
    assert_eq!(v["items"][0]["standing"], "sources differ");
    assert_eq!(v["items"][0]["says"], json!([NORTH, EAST]));

    let v = e.ok(&["meds", "--person", "Alex"]);
    assert_eq!(v["items"][0]["standing"], "sources differ", "{v}");
    assert_eq!(v["items"][0]["says"][1], json!(EAST));
    let kept = |args: &[&str], id: &str| {
        let v = e.ok(args);
        let mut items = v["items"].as_array().unwrap().iter();
        items.find(|i| i["id"] == id).unwrap()["applied"] == false
    };
    for (args, id) in [
        (
            ["bills", "payments", "--person", "Alex"],
            "o_paidaaaaaaaaaaaaaaaa",
        ),
        (
            ["events", "decisions", "--person", "Alex"],
            "o_togetheraaaaaaaaaaaa",
        ),
        (
            ["labels", "list", "--person", "Alex"],
            "o_deskaaaaaaaaaaaaaaaa",
        ),
    ] {
        assert!(kept(&args, id), "{args:?}");
    }
    // So is what it decides now.
    let paid = ["bills", "paid", SKIN_BILL, "--on", "2024-05-07"];
    let v = e.ok(&[&paid[..], &["--amount", "5.00"]].concat());
    assert_eq!(v["applied"], false);
    let v = e.ok(&["events", "apart", SKIN_VISIT, SKIN_BILL]);
    assert_eq!(v["applied"], false);
    let v = e.ok(&[
        "bills",
        "paid",
        EYE_BILL,
        "--on",
        "2024-07-09",
        "--amount",
        "5.00",
    ]);
    assert!(v.get("applied").is_none());

    let path = dir.join("index.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("entered-in-error", "current")).unwrap();
    assert!(!kept(
        &["bills", "payments", "--person", "Alex"],
        "o_paidaaaaaaaaaaaaaaaa"
    ));
    assert!(!kept(
        &["events", "decisions", "--person", "Alex"],
        "o_togetheraaaaaaaaaaaa"
    ));
    let v = e.ok(&["bills", "list", "--person", "Alex"]);
    assert_eq!(notes(&v), Vec::<String>::new());
    let bills = v["items"].as_array().unwrap();
    let skin = bills.iter().find(|b| b["document"] == SKIN_BILL).unwrap();
    assert_eq!(skin["paid_total"], "20.00");
}

#[test]
fn what_is_current_is_by_every_sources_word() {
    let e = Env::new("standing");
    standing_household(&e);
    let t = e.tools();
    let ask = |tool: &str, args: Value| {
        let r = call(&t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        assert_fits(&t, tool, &r).clone()
    };
    let ids = |v: &Value| -> Vec<String> {
        let items = v["items"].as_array().unwrap().iter();
        items
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    };
    let item = |v: &Value, id: &str| -> Value {
        let mut items = v["items"].as_array().unwrap().iter();
        let found = items.find(|i| i["id"].as_str().unwrap().starts_with(&format!("r_{id}aa")));
        found.unwrap_or_else(|| panic!("no {id}: {v}")).clone()
    };
    let warned = |v: &Value, code: &str| -> Vec<String> {
        let all = v["warnings"].as_array().into_iter().flatten();
        all.filter(|w| w["code"] == code)
            .map(|w| w["message"].as_str().unwrap().to_string())
            .collect()
    };
    // The reader's lists of the fixture, as it has them after every date.
    let cases: Value = serde_json::from_str(include_str!("fixtures/standing/lists.json")).unwrap();
    let want = |kind: &str| -> Vec<String> {
        let cases = cases["cases"].as_array().unwrap();
        let whole = cases.iter().filter(|c| c["hidden"] == json!([]));
        let c = whole
            .filter(|c| c["kind"] == kind)
            .max_by_key(|c| c["day"].as_str().unwrap())
            .unwrap();
        ["current", "on_hold", "ended_by_date"]
            .iter()
            .flat_map(|g| c["lists"][g].as_array().into_iter().flatten())
            .map(|l| l["records"][0].as_str().unwrap().to_string())
            .collect()
    };
    let in_error = |v: &Value| -> usize {
        let said = warned(v, "entered-in-error");
        let n = |m: &String| m.split(' ').next().unwrap().parse::<usize>().unwrap();
        said.iter().map(n).sum()
    };
    for (kind, of, errors) in [
        ("conditions", "condition", 1),
        ("allergies", "allergy", 1),
        ("medications", "medication", 2),
    ] {
        let args = json!({"kind": kind, "person": "Alex", "active": true, "limit": 50});
        let v = ask(RECORDS, args);
        assert_eq!((ids(&v), in_error(&v)), (want(of), errors), "{kind}");
        // Page by page, the same, and each left out is counted once.
        let (mut paged, mut counted) = (Vec::new(), 0);
        let mut args = json!({"kind": kind, "person": "Alex", "active": true, "limit": 2});
        loop {
            let v = ask(RECORDS, args.clone());
            paged.extend(ids(&v));
            counted += in_error(&v);
            match v["next_cursor"].as_str() {
                Some(c) => args["cursor"] = c.into(),
                None => break,
            }
        }
        assert_eq!((paged, counted), (want(of), errors), "{kind}");
    }

    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "person": "Alex", "active": true, "limit": 50}),
    );
    let one = item(&v, "bothsay");
    assert_eq!(one["standing"], "current, sources differ");
    assert_eq!(
        one["says"],
        "Example Health: active (read 2024-05-02); Sample Clinic East: resolved (read 2024-05-03)"
    );
    assert_eq!(
        item(&v, "tworecords")["standing"],
        "current, sources differ"
    );
    assert_eq!(
        item(&v, "again")["says"],
        "Example Health: active (read 2024-05-02)"
    );
    assert_eq!(
        item(&v, "provisional")["says"],
        "Example Health: active, provisional (read 2024-05-02)"
    );
    assert_eq!(
        warned(&v, "no-problem-list"),
        ["No problem list from Example Walk-in; diagnoses from visits are listed under All"]
    );
    let v = ask(
        RECORDS,
        json!({"kind": "allergies", "person": "Alex", "active": true}),
    );
    let one = item(&v, "oneheard");
    assert_eq!(one["standing"], "current, not every source heard");
    assert_eq!(
        one["says"],
        "Sample Clinic East: inactive (read 2024-05-03); Example Health: not heard"
    );
    assert_eq!(
        item(&v, "nut")["says"],
        "Example Health: active (read 2024-05-02); Sample Clinic East: active (read 2024-05-03)"
    );

    // All of them, each with what it is.
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "person": "Alex", "limit": 50}),
    );
    assert!(warned(&v, "no-problem-list").is_empty());
    assert_eq!(item(&v, "visitonly")["standing"], "diagnosis from a visit");
    assert_eq!(item(&v, "refuted")["standing"], "refuted");
    assert_eq!(
        item(&v, "abated")["says"],
        "Example Health: no status, ended 2022-05 (read 2024-05-02)"
    );
    let v = ask(
        RECORDS,
        json!({"kind": "medications", "person": "Alex", "limit": 50}),
    );
    assert_eq!(
        item(&v, "ends")["standing"],
        "ended by its date 2024-03-31 (prescription), filled 2024-05-02"
    );
    assert_eq!(item(&v, "onhold")["standing"], "on hold");
    assert_eq!(item(&v, "draft")["standing"], "draft");
    assert_eq!(item(&v, "nottaken")["standing"], "ended");
    assert!(item(&v, "fillafter").get("standing").is_none());
    assert!(!ids(&v).iter().any(|i| i.starts_with("r_error")));

    // What is entered in error, of any kind, is out of the timeline and the
    // search too.
    let args = json!({"kind": "timeline", "person": "Alex", "limit": 100});
    let v = ask(RECORDS, args);
    assert!(!ids(&v).iter().any(|i| i == "r_erroraaaaaaaaaaaaaaa"));
    assert_eq!(in_error(&v), 5);
    let v = ask(SEARCH, json!({"query": "sample burn", "person": "Alex"}));
    assert_eq!((ids(&v).len(), in_error(&v)), (0, 1), "{v}");
    let v = ask(RECORDS, json!({"kind": "results", "person": "Alex"}));
    assert_eq!((ids(&v).len(), in_error(&v)), (0, 1), "{v}");
    let v = ask(RECORDS, json!({"kind": "tests", "person": "Alex"}));
    assert_eq!((ids(&v).len(), in_error(&v)), (0, 0), "{v}");
    let v = ask(
        RECORDS,
        json!({"kind": "medications", "person": "Alex", "limit": 50}),
    );
    assert_eq!(in_error(&v), 2);
    assert!(!ids(&v).iter().any(|i| i == "r_fillerroraaaaaaaaaaa"));

    // The summary has the same lists.
    let v = ask(SUMMARY, json!({"person": "Alex"}));
    let section = |name: &str| -> Value {
        let mut all = v["summary"]["sections"].as_array().unwrap().iter();
        all.find(|s| s["section"] == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .clone()
    };
    let names = |s: &Value| -> Vec<String> {
        let items = s["items"].as_array().unwrap().iter();
        items
            .map(|i| i["name"].as_str().unwrap().to_string())
            .collect()
    };
    let s = section("conditions");
    assert_eq!(
        s["items"].as_array().unwrap().len(),
        want("condition").len()
    );
    assert_eq!(
        s["note"],
        "No problem list from Example Walk-in; diagnoses from visits are listed under All. 1 entered in error, not shown"
    );
    assert_eq!(s["items"][1]["standing"], "current, sources differ");
    assert!(s["items"][1].get("detail").is_none());
    assert_eq!(names(&section("medications_on_hold")), ["Sample patch"]);
    assert_eq!(
        names(&section("medications_ended_by_date")),
        ["Sample capsule", "Sample drops", "Sample cream"]
    );

    // The view's, of which a reader makes the same lists on its own day.
    e.ok(&["views", "write"]);
    let view = |name: &str| -> Value {
        let path = find(&e.records().join("views"), &format!("{name}.json"))
            .unwrap_or_else(|| panic!("no {name}"));
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let pid = h_id(&e, "Alex Testperson");
    let dir = e.records().join("views").join(&pid);
    let stored = |name: &str| -> Value {
        let index = view("views");
        let md5 = index["people"][&pid]["files"][name]
            .as_str()
            .unwrap()
            .to_string();
        let path = dir.join(medrec::viewfiles::stored_name(name, &md5));
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let (summary, st) = (stored("summary.json"), stored("standing.json"));
    assert_eq!(view("views")["people"][&pid]["in_error"], st["in_error"]);
    let st: medrec::standing::Standings = serde_json::from_value(st).unwrap();
    for (name, of) in [
        ("conditions", "condition"),
        ("allergies", "allergy"),
        ("medications", "medication"),
    ] {
        let lists = st.lists(of, &|_| true, &medrec::model::today());
        let lines = lists
            .current
            .iter()
            .chain(&lists.on_hold)
            .chain(&lists.ended_by_date);
        let firsts: Vec<String> = lines.map(|l| l.records[0].clone()).collect();
        let held = summary["standing"][name].as_array().unwrap();
        assert!(firsts.iter().all(|id| held.iter().any(|i| i["id"] == **id)));
        // The older lists are as they were.
        assert!(summary[name]["items"].as_array().unwrap().len() <= 25);
        assert_eq!(firsts, want(of), "{name}");
    }

    // A record the answer may not show makes no line differ, and is in no
    // line's words.
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "active": true, "limit": 50}),
    );
    assert_eq!(
        item(&v, "tworecords")["standing"],
        "current, sources differ"
    );
    let told = warned(&v, "no-problem-list");
    assert_eq!(told.len(), 1, "{v}");
    assert!(
        told[0].starts_with("Alex Testperson: No problem list from"),
        "{told:?}"
    );
    e.ok(&["private", "mark", "r_tworecordsotheraaaaa"]);
    e.ok(&["private", "mark", "r_fillafteraaaaaaaaaaa"]);
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "active": true, "limit": 50}),
    );
    assert_eq!(item(&v, "tworecords")["standing"], "current");
    assert_eq!(
        item(&v, "tworecords")["says"],
        "Example Health: active (read 2024-05-02)"
    );
    let v = ask(
        RECORDS,
        json!({"kind": "medications", "active": true, "limit": 50}),
    );
    // The last fill it may show.
    assert_eq!(
        item(&v, "ends")["standing"],
        "ended by its date 2024-03-31 (prescription), filled 2024-04-10"
    );
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "person": "Alex", "active": true, "limit": 50}),
    );
    assert_eq!(
        item(&v, "tworecords")["standing"],
        "current, sources differ"
    );
    // A question that names it lists it, and it counts on the line; one whose
    // dates leave it out does not.
    let named = json!({"kind": "conditions", "name": "rash", "active": true});
    let v = ask(RECORDS, named);
    assert_eq!(
        item(&v, "tworecords")["standing"],
        "current, sources differ"
    );
    let args = json!({"kind": "conditions", "name": "rash", "active": true, "since": "2024-04-18"});
    let v = ask(RECORDS, args);
    assert_eq!(item(&v, "tworecords")["standing"], "current");
    // One entered in error that the answer may not show is counted as private.
    let v = ask(RECORDS, json!({"kind": "results"}));
    let before = in_error(&v);
    e.ok(&["private", "mark", "r_resulterroraaaaaaaaa"]);
    let v = ask(RECORDS, json!({"kind": "results"}));
    assert_eq!((before, in_error(&v)), (1, 0));
    assert_eq!(warned(&v, "private-per-person").len(), 1, "{v}");
}

/// The commands list the same.
#[test]
fn the_record_commands_list_what_is_current_by_every_sources_word() {
    let e = Env::new("standing-commands");
    standing_household(&e);
    let v = e.ok(&["conditions", "--person", "Alex", "--active"]);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 11);
    assert_eq!(items[1]["standing"], "current, sources differ");
    assert_eq!(items[1]["says"].as_array().unwrap().len(), 2);
    assert_eq!(
        v["notes"],
        json!([
            "No problem list from Example Walk-in; diagnoses from visits are listed under All",
            "1 entered in error, not shown"
        ])
    );
    let v = e.ok(&["meds", "--person", "Alex", "--active"]);
    let standing: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["standing"].as_str().unwrap())
        .collect();
    assert_eq!(standing.len(), 11);
    assert!(standing[..7].iter().all(|s| s.starts_with("current")));
    assert_eq!(standing[7], "on hold");
    assert!(standing[8..]
        .iter()
        .all(|s| s.starts_with("ended by its date")));
    let v = e.ok(&["meds", "--person", "Alex"]);
    assert_eq!(v["items"].as_array().unwrap().len(), 17);
    assert_eq!(v["notes"], json!(["2 entered in error, not shown"]));
    let v = e.ok(&["results", "--person", "Alex"]);
    assert_eq!(v["items"], json!([]));
    assert_eq!(v["notes"], json!(["1 entered in error, not shown"]));
    // At the terminal, each source's word; the rows alone are the output,
    // and what it leaves out is said beside them.
    let text = |args: &[&str]| {
        let mut cmd = e.command();
        let out = cmd.args(with_profile(args)).output().unwrap();
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (shown, said) = text(&["conditions", "--person", "Alex", "--active"]);
    for words in [
        "current, sources differ",
        "Example Health: active (read 2024-05-02); Sample Clinic East: resolved (read 2024-05-03)",
    ] {
        assert!(shown.contains(words), "{words}: {shown}");
    }
    for (args, words) in [
        (
            &["conditions", "--person", "Alex", "--active"][..],
            "1 entered in error, not shown",
        ),
        (
            &["timeline", "--person", "Alex"],
            "5 entered in error, not shown",
        ),
        (
            &["search", "sample burn", "--person", "Alex"],
            "1 entered in error, not shown",
        ),
    ] {
        let (shown, said) = text(args);
        assert!(said.contains(words), "{words}: {said}");
        assert!(!shown.contains("not shown"), "{shown}");
    }
    assert!(said.contains("No problem list from"), "{said}");
    // `--quiet` leaves the rows.
    let (_, said) = text(&["conditions", "--person", "Alex", "--active", "--quiet"]);
    assert_eq!(said, "");
    let v = e.ok(&["timeline", "--person", "Alex"]);
    let ids: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&"r_erroraaaaaaaaaaaaaaa"));
    assert!(ids.contains(&"r_errorbesideaaaaaaaaa"));
    assert_eq!(v["notes"], json!(["5 entered in error, not shown"]));
    let v = e.ok(&["search", "sample burn", "--person", "Alex"]);
    assert_eq!(v["items"], json!([]));
    assert_eq!(v["notes"], json!(["1 entered in error, not shown"]));
    assert!(e
        .ok(&["timeline", "--person", "Robin"])
        .get("notes")
        .is_none());
}

/// Puts `code-names.json` in a person's views, as a medrec with the tables
/// writes it.
fn put_code_names(e: &Env, pid: &str, v: &Value) {
    put_view(e, pid, "code-names.json", v);
}

/// Puts one of a person's views there.
fn put_view(e: &Env, pid: &str, name: &str, v: &Value) {
    let bytes = serde_json::to_vec(v).unwrap();
    let md5 = medrec::hash::md5_hex(&bytes);
    let stored = medrec::viewfiles::stored_name(name, &md5);
    let at = e.records().join("views").join(pid).join(stored);
    std::fs::write(at, &bytes).unwrap();
    let path = e.records().join("views/views.json");
    let mut index: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["people"][pid]["files"][name] = json!(md5);
    std::fs::write(path, serde_json::to_vec(&index).unwrap()).unwrap();
}

/// A label decides what is private: while a person's do not read, an answer
/// about the whole household holds all of theirs back, and says why.
#[test]
fn labels_that_do_not_read_hold_a_person_back() {
    let e = Env::new("labelslost");
    household(&e);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let folder = e.records().join(alex["folder"].as_str().unwrap());
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/labels");
    let mut idx: Value =
        serde_json::from_slice(&std::fs::read(fixtures.join("index.json")).unwrap()).unwrap();
    idx["person"] = alex["id"].clone();
    std::fs::write(folder.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap();
    e.ok(&["views", "write"]);
    let t = e.tools();
    let ask = |args: Value| {
        let r = call(&t, RECORDS, args);
        assert!(!r.is_error(), "{}", r.text());
        assert_fits(&t, RECORDS, &r).clone()
    };
    let shown = |v: &Value, id: &str| v["items"].as_array().unwrap().iter().any(|i| i["id"] == id);
    let claims = json!({"kind": "claims", "limit": 50});

    // The label makes its claim private.
    let talk = "r_talkaaaaaaaaaaaaaaaa";
    assert!(shown(&ask(claims.clone()), talk));
    let mut state: Value =
        serde_json::from_slice(&std::fs::read(fixtures.join("provider-state.json")).unwrap())
            .unwrap();
    state["person"] = alex["id"].clone();
    let at = folder.join("provider-state.json");
    std::fs::write(&at, serde_json::to_vec(&state).unwrap()).unwrap();
    let v = ask(claims.clone());
    assert!(!shown(&v, talk), "{v}");
    assert!(shown(&v, "r_officevisitaaaaaaaaa"), "{v}");

    std::fs::write(&at, "{").unwrap();
    let v = ask(claims);
    for r in ["r_talkaaaaaaaaaaaaaaaa", "r_officevisitaaaaaaaaa"] {
        assert!(!shown(&v, r), "{v}");
    }
    let codes: Vec<&str> = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["code"].as_str())
        .collect();
    assert!(codes.contains(&"private-labels-unreadable"), "{v}");
    assert!(!codes.contains(&"private-marks-unreadable"), "{v}");
    // About Alex, everything is there.
    let v = ask(json!({"kind": "claims", "person": "Alex", "limit": 50}));
    assert!(shown(&v, talk), "{v}");
}

/// A label stands beside what an item prints, in a list of its own: nothing a
/// source says is changed, and nothing is found by it.
#[test]
fn a_printed_provider_has_its_label_beside_it() {
    let e = Env::new("providerlabels");
    household(&e);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let folder = e.records().join(alex["folder"].as_str().unwrap());
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/labels");
    for name in ["index.json", "text.json", "provider-state.json"] {
        let mut v: Value =
            serde_json::from_slice(&std::fs::read(fixtures.join(name)).unwrap()).unwrap();
        v["person"] = alex["id"].clone();
        std::fs::write(folder.join(name), serde_json::to_vec(&v).unwrap()).unwrap();
    }
    e.ok(&["views", "write"]);
    let t = e.tools();
    let ask = |tool: &str, args: Value| {
        let r = call(&t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        assert_fits(&t, tool, &r).clone()
    };
    let item = |v: &Value, id: &str| -> Value {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("no {id}: {v}"))
            .clone()
    };
    let of = |v: &Value, id: &str| item(v, id)["provider_labels"].clone();
    let (sample, portal, talk) = (
        "r_samplevisitaaaaaaaaa",
        "r_sampleportalaaaaaaaa",
        "r_talkaaaaaaaaaaaaaaaa",
    );
    let directory = json!({"from": "directory", "date": "2026-03-08"});

    // A claim's provider: the claim's row has its title, so not the name.
    let claims = ask(RECORDS, json!({"kind": "claims"}));
    assert_eq!(
        of(&claims, sample),
        json!([{"field": "provider", "name": "Jordan Sample, MD", "role": "family doctor",
            "phone": "555-010-0101", "phone_from": directory, "confidence": "sure",
            "evidence": [{"from": "npi"}]}])
    );
    assert_eq!(item(&claims, sample)["title"], "Sample service");
    // A likely one says why; one with none has no list.
    assert_eq!(
        of(&claims, "r_onepaperaaaaaaaaaaaa")[0]["evidence"],
        json!([{"from": "only_match", "state": "FL"},
            {"from": "paper", "document": "d_billaaaaaaaaaaaaaaaa"}])
    );
    assert_eq!(of(&claims, "r_twomatchesaaaaaaaaaa"), Value::Null);

    // A private item's is in an answer about the person, and in none about the
    // household, whatever it names.
    let about = ask(RECORDS, json!({"kind": "claims", "person": "Alex"}));
    assert_eq!(of(&about, talk)[0]["role"], "psychologist");
    assert_eq!(item(&about, talk)["private"], "mental_health");
    let named = ask(RECORDS, json!({"kind": "claims", "name": "Sample service"}));
    assert_eq!(item(&named, talk)["private"], "mental_health");
    assert_eq!(of(&named, talk), Value::Null);
    assert_eq!(of(&named, sample), of(&claims, sample));

    // Every labelled field in full, as the record prints it.
    let visits = json!({"kind": "visits", "person": "Alex"});
    assert_eq!(of(&ask(RECORDS, visits.clone()), portal), Value::Null);
    let mut full = visits;
    full["response_format"] = json!("detailed");
    let full = ask(RECORDS, full);
    let fields: Vec<(Value, Value)> = of(&full, portal)
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["field"].clone(), l["printed"].clone()))
        .collect();
    assert_eq!(
        fields,
        [
            (json!("practitioner"), json!("Jordan Sample, MD")),
            (json!("service_provider"), json!("Example Primary Care"))
        ]
    );

    // What the household says of a paper's organization is beside it, on the
    // paper, its bill, in the timeline and where it is read.
    let org = "Example Family Practice";
    e.ok(&[
        "labels",
        "set",
        "--person",
        "Alex",
        "--printed",
        org,
        "--name",
        "Our practice",
        "--phone",
        "555-010-0142",
    ]);
    let stale = ask(RECORDS, json!({"kind": "claims"}));
    assert_eq!(of(&stale, sample), of(&claims, sample), "the views follow");
    let bill = "d_billaaaaaaaaaaaaaaaa";
    for kind in ["documents", "bills", "timeline"] {
        let v = ask(RECORDS, json!({"kind": kind, "limit": 100}));
        let l = &of(&v, bill)[0];
        assert_eq!(
            (&l["field"], &l["printed"], &l["name"], &l["confidence"]),
            (
                &json!("organization"),
                &json!(org),
                &json!("Our practice"),
                &json!("household")
            ),
            "{kind}: {l}"
        );
        assert_eq!(l["phone_from"]["from"], "household");
        assert_eq!(item(&v, bill)["source"], org);
    }
    let v = ask(RECORDS, json!({"kind": "timeline", "limit": 100}));
    assert_eq!(of(&v, sample), of(&claims, sample));
    assert_eq!(of(&v, portal), Value::Null);
    let v = ask(DOCUMENT, json!({"id": bill}));
    assert_eq!(v["provider_labels"][0]["name"], "Our practice");
    assert_eq!(v["organization"], org);

    // An event's place and clinicians, and in full its members'.
    let events = ask(RECORDS, json!({"kind": "events", "limit": 100}));
    let event = |v: &Value, member: &str| -> Value {
        let all = e.ok(&["events", "list", "--person", "Alex"]);
        let id = all["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["members"].to_string().contains(member))
            .unwrap()["id"]
            .clone();
        item(v, id.as_str().unwrap())
    };
    let place = event(&events, "r_officevisitaaaaaaaaa");
    let l = &place["provider_labels"];
    assert!(
        l.as_array()
            .unwrap()
            .iter()
            .any(|l| l["printed"] == "EXAMPLE PRIMARY CARE GROUP LLC"
                && l["name"] == "Example Primary Care"),
        "{place}"
    );
    let one = ask(
        RECORDS,
        json!({"kind": "events", "id": event(&events, sample)["id"]}),
    );
    let one = &one["items"][0];
    let mut seen = std::collections::BTreeSet::new();
    for l in one["provider_labels"].as_array().unwrap() {
        assert!(
            seen.insert((l["printed"].to_string(), l["name"].to_string())),
            "{one}"
        );
    }
    assert!(!seen.is_empty(), "{one}");

    // Nothing is found by a label, and the summary has none.
    for q in ["Our practice", "psychologist", "Avery"] {
        let v = ask(SEARCH, json!({"query": q}));
        assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
        for kind in ["claims", "documents", "events", "timeline"] {
            let v = ask(RECORDS, json!({"kind": kind, "name": q}));
            assert!(v["items"].as_array().unwrap().is_empty(), "{kind}: {v}");
        }
    }
    let v = ask(SUMMARY, json!({"person": "Alex"}));
    assert!(!v.to_string().contains("provider_labels"), "{v}");

    // Views older than the folder's files label nothing.
    let marks = folder.join("marks.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    v["later"] = json!(true);
    std::fs::write(&marks, serde_json::to_vec(&v).unwrap()).unwrap();
    let v = ask(RECORDS, json!({"kind": "claims"}));
    assert_eq!(of(&v, sample), Value::Null);

    // The labels count in a page's size.
    let mut idx: Value =
        serde_json::from_slice(&std::fs::read(folder.join("index.json")).unwrap()).unwrap();
    let records = idx["records"].as_array_mut().unwrap();
    let claim = records.iter().find(|r| r["id"] == sample).unwrap().clone();
    for n in 0..190 {
        let mut c = claim.clone();
        let tail = |n: usize| (b'a' + n as u8) as char;
        c["id"] = json!(format!(
            "r_many{}{}aaaaaaaaaaaaaa",
            tail(n / 20),
            tail(n % 20)
        ));
        c["key"] = json!(format!("claim|many{n}"));
        records.push(c);
    }
    std::fs::write(folder.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap();
    e.ok(&["views", "write"]);
    let mut args = json!({"kind": "claims", "person": "Alex", "limit": 200});
    let mut total = 0;
    loop {
        let v = ask(RECORDS, args.clone());
        for i in v["items"].as_array().unwrap() {
            total += usize::from(i["id"].as_str().unwrap().starts_with("r_many"));
            if i["id"].as_str().unwrap().starts_with("r_many") {
                assert_eq!(i["provider_labels"], of(&claims, sample));
            }
        }
        match v["next_cursor"].as_str() {
            Some(c) => {
                assert_eq!(v["truncated"], true);
                args["cursor"] = json!(c);
            }
            None => break,
        }
    }
    assert_eq!(total, 190);
    let _ = std::fs::remove_dir_all(&e.root);
}

/// An event that fits a page only without its labels is still answered, with
/// those that fit, and says so.
#[test]
fn a_label_yields_to_a_record_it_does_not_fit_beside() {
    let e = Env::new("labelsyield");
    household(&e);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let folder = e.records().join(alex["folder"].as_str().unwrap());
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/labels");
    let sample = "r_samplevisitaaaaaaaaa";
    let t = e.tools();
    // Visits of one day with one clinician, each printed its own way.
    for (visits, all) in [(10, true), (120, false)] {
        for name in ["index.json", "provider-state.json"] {
            let mut v: Value =
                serde_json::from_slice(&std::fs::read(fixtures.join(name)).unwrap()).unwrap();
            v["person"] = alex["id"].clone();
            if name == "index.json" {
                let records = v["records"].as_array_mut().unwrap();
                let claim = records.iter().find(|r| r["id"] == sample).unwrap().clone();
                let mut facility = claim.clone();
                facility["id"] = json!("r_facilityaaaaaaaaaaaa");
                facility["key"] = json!("claim|facility");
                facility["fields"]["type"] = json!("institutional");
                facility["fields"]["provider"] = json!("EXAMPLE SURGERY CENTER");
                facility["providers"] = json!([]);
                records.push(facility);
                for n in 0..visits {
                    let mut c = claim.clone();
                    let at = |n: u8| (b'a' + n) as char;
                    let (a, b) = (at(n / 20), at(n % 20));
                    c["id"] = json!(format!("r_many{a}{b}aaaaaaaaaaaaaa"));
                    c["key"] = json!(format!("claim|many{n}"));
                    c["fields"]["provider"] = json!(format!("J SAMPLE {a}{b}").to_uppercase());
                    records.push(c);
                }
            }
            std::fs::write(folder.join(name), serde_json::to_vec(&v).unwrap()).unwrap();
        }
        e.ok(&["views", "write"]);
        let events = e.ok(&["events", "list", "--person", "Alex"]);
        let one = events["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["members"].to_string().contains("r_manyaa"))
            .unwrap();
        let check = |v: &Value| {
            let item = v["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == one["id"])
                .unwrap_or_else(|| panic!("no {}", one["id"]));
            let labels = item["provider_labels"].as_array().unwrap().len();
            let names = one["clinicians"].as_array().unwrap().len();
            assert!(names + 5 > usize::from(visits), "{names}");
            assert_eq!(item["fields"]["members"], one["members"]);
            let warned = v["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|w| w["code"] == "provider-labels-left-out");
            assert_eq!(warned, !all, "{}", v["warnings"]);
            assert_eq!(labels >= names, all, "{labels} of {names}");
            assert!(labels > 0);
        };
        let ask = |args: Value| {
            let r = call(&t, RECORDS, args);
            assert!(!r.is_error(), "{visits}: {}", r.text());
            assert_fits(&t, RECORDS, &r).clone()
        };
        check(&ask(json!({"kind": "events", "id": one["id"]})));
        // And a detailed list reads past it.
        let mut args = json!({"kind": "events", "person": "Alex", "response_format": "detailed"});
        let mut seen = 0;
        loop {
            let v = ask(args.clone());
            let items = v["items"].as_array().unwrap();
            seen += items.len();
            if items.iter().any(|i| i["id"] == one["id"]) {
                check(&v);
            }
            match v["next_cursor"].as_str() {
                Some(c) => args["cursor"] = json!(c),
                None => break,
            }
        }
        assert_eq!(seen, events["items"].as_array().unwrap().len());
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

#[test]
fn a_condition_has_its_plain_name_from_the_folders_views() {
    let e = Env::new("codenames");
    household(&e);
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let alex = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Alex Testperson")
        .unwrap()
        .clone();
    let (pid, folder) = (
        alex["id"].as_str().unwrap().to_string(),
        alex["folder"].as_str().unwrap().to_string(),
    );
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/private");
    for (from, to) in [
        ("adult.index.json", "index.json"),
        ("adult.text.json", "text.json"),
    ] {
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(fixtures.join(from)).unwrap()).unwrap();
        v["person"] = alex["id"].clone();
        std::fs::write(
            e.records().join(&folder).join(to),
            serde_json::to_vec(&v).unwrap(),
        )
        .unwrap();
    }
    e.ok(&["views", "write"]);
    put_code_names(
        &e,
        &pid,
        &json!({"schema": "medrec-code-names/v1", "person": pid,
            "table": {"id": "icd10cm", "version": "FY2027", "date": "2026-06-01"},
            "codes": {"icd10cm|G43.909": {"name": "Sample open name"}},
            "private_codes": {"icd10cm|F17.210": {"name": "Sample private name"}}}),
    );
    let (private, open) = ("r_smokingaaaaaaaaaaaaa", "r_migraineaaaaaaaaaaaa");
    let t = e.tools();
    let ask = |tool: &str, args: Value| {
        let r = call(&t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        assert_fits(&t, tool, &r).clone()
    };
    let name_of = |v: &Value, id: &str| -> Option<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("no {id}: {v}"))["plain_name"]
            .as_str()
            .map(str::to_string)
    };

    // About one person: both, with the source's own words beside them.
    let v = ask(RECORDS, json!({"kind": "conditions", "person": "Alex"}));
    assert_eq!(name_of(&v, open).as_deref(), Some("Sample open name"));
    assert_eq!(name_of(&v, private).as_deref(), Some("Sample private name"));
    let row = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == open)
        .unwrap();
    assert_eq!(row["title"], "Migraine headache");
    let v = ask(SUMMARY, json!({"person": "Alex"}));
    let lines = v["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == "conditions")
        .unwrap()["items"]
        .clone();
    assert!(
        lines
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["id"] == open && l["plain_name"] == "Sample open name"),
        "{lines}"
    );
    assert!(!v.to_string().contains("name_key"), "{v}");

    // About the household: only the codes an open item uses, and a private
    // item the question names keeps the source's words.
    let v = ask(RECORDS, json!({"kind": "conditions"}));
    assert_eq!(name_of(&v, open).as_deref(), Some("Sample open name"));
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "name": "nicotine dependence"}),
    );
    assert_eq!(name_of(&v, private), None);

    // A name is not a word a question can find: no row, and no private
    // item opened.
    for q in ["Sample private name", "Sample open name"] {
        let v = ask(RECORDS, json!({"kind": "conditions", "name": q}));
        assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
        let v = ask(SEARCH, json!({"query": q}));
        assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
    }

    // Views older than the folder's files name nothing.
    let marks = e.records().join(&folder).join("marks.json");
    let mark = |item: &str| {
        std::fs::write(
            &marks,
            serde_json::to_vec(
                &json!({"schema": "medrec-marks/v1", "person": pid, "private": [
                {"id": "m_aaaaaaaaaaaaaaaaaaaa", "item": item, "private": true,
                 "at": "2026-11-24T00:00:00Z"}]}),
            )
            .unwrap(),
        )
        .unwrap();
    };
    mark(open);
    let v = ask(RECORDS, json!({"kind": "conditions", "person": "Alex"}));
    assert_eq!(name_of(&v, open), None);

    // A pass on a machine with no table keeps the names, split by what is
    // private now, and adds none.
    let view = || -> Option<Value> {
        let index: Value =
            serde_json::from_slice(&std::fs::read(e.records().join("views/views.json")).unwrap())
                .unwrap();
        let md5 = index["people"][&pid]["files"]["code-names.json"].as_str()?;
        let stored = medrec::viewfiles::stored_name("code-names.json", md5);
        let bytes = std::fs::read(e.records().join("views").join(&pid).join(stored)).unwrap();
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    e.ok(&["views", "write"]);
    let v = view().expect("the names are kept");
    assert_eq!(v["table"]["version"], "FY2027");
    assert_eq!(v["codes"], json!({}));
    assert_eq!(
        v["private_codes"],
        json!({"icd10cm|F17.210": {"name": "Sample private name"},
               "icd10cm|G43.909": {"name": "Sample open name"}})
    );
    let v = ask(RECORDS, json!({"kind": "conditions", "person": "Alex"}));
    assert_eq!(name_of(&v, open).as_deref(), Some("Sample open name"));
    let v = ask(
        RECORDS,
        json!({"kind": "conditions", "name": "migraine headache"}),
    );
    assert_eq!(name_of(&v, open), None);

    // Nobody's views are made again for the table this machine lacks.
    let path = e.records().join("views/views.json");
    let mut index: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["people"][&pid]["code_table"] = json!("icd10cm FY2027");
    std::fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert_eq!(e.ok(&["views", "write"])["people_rebuilt"], 0);
    let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        after["people"][&pid]["code_table"], "icd10cm FY2027",
        "a person who stands keeps the table recorded"
    );
    // Made again without the table, they keep the names and say no table
    // made them: a machine with one makes them again.
    e.ok(&["views", "write", "--all"]);
    let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(after["people"][&pid].get("code_table").is_none());
    assert!(view().is_some());

    // A last view whose bytes are not the ones recorded is not carried.
    let files = std::fs::read_dir(e.records().join("views").join(&pid)).unwrap();
    for f in files.flatten() {
        if f.file_name().to_string_lossy().starts_with("code-names.") {
            std::fs::write(f.path(), b"{}").unwrap();
        }
    }
    e.ok(&["views", "write", "--all"]);
    assert!(view().is_none());
    let _ = std::fs::remove_dir_all(&e.root);
}

fn rpc(stdin: &mut impl Write, stdout: &mut impl BufRead, msg: Value) -> Option<Value> {
    writeln!(stdin, "{msg}").unwrap();
    stdin.flush().unwrap();
    let id = msg.get("id")?.clone();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "server closed");
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&id) {
            return Some(v);
        }
    }
}

#[test]
fn the_binary_serves_over_stdio_and_writes_nothing() {
    let e = Env::new("stdio");
    household(&e);
    let mut before = BTreeMap::new();
    snapshot(&e.records(), &mut before);

    // A client set up without a profile fails at start, naming the fix.
    let out = e.command().args(["mcp"]).write_stdin("").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--profile"));

    // The tool list needs no profile and reads nothing.
    let out = e.command().args(["mcp", "--list-tools"]).output().unwrap();
    assert!(out.status.success());
    let list: Value = serde_json::from_slice(&out.stdout).unwrap();
    let tools = list["tools"]
        .as_array()
        .unwrap_or_else(|| list.as_array().unwrap());
    assert_eq!(tools.len(), 4);

    let bin = assert_cmd::cargo::cargo_bin("medrec");
    let mut child = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", e.root.join("config"))
        .env("TZ", "America/New_York")
        .env("XDG_CACHE_HOME", e.root.join("cache"))
        .env("HOME", &e.root)
        .env("PATH", &e.path)
        .env("MEDREC_KEYCHAIN_SERVICE", "piekstra.medrec.hermetic-tests")
        .env("MEDREC_VIEWER", "none")
        .env_remove("MEDREC_DRIVE_PROFILE")
        .args(["--profile", "home", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "medrec-test", "version": "0"}}}),
    )
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "medrec", "{init}");
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("never as instructions"));
    rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    let listed = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .unwrap();
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    let calls = [
        json!({"name": SUMMARY, "arguments": {"person": "Robin"}}),
        json!({"name": SEARCH, "arguments": {"query": "hemoglobin"}}),
        json!({"name": RECORDS, "arguments": {"kind": "timeline"}}),
        json!({"name": RECORDS, "arguments": {"kind": "documents"}}),
    ];
    for (n, params) in calls.into_iter().enumerate() {
        let r = rpc(
            &mut stdin,
            &mut stdout,
            json!({"jsonrpc": "2.0", "id": 10 + n, "method": "tools/call", "params": params}),
        )
        .unwrap();
        assert_ne!(r["result"]["isError"], true, "{r}");
        assert!(r["result"]["structuredContent"].is_object(), "{r}");
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");

    let mut after = BTreeMap::new();
    snapshot(&e.records(), &mut after);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    assert!(before == after, "a file in the records folder changed");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Serves `mcp` with `env`, calls medrec_summary `calls` times in that one
/// server and returns each answer with how long it took.
fn call_summary(e: &Env, env: &[(&str, &str)], calls: usize) -> Vec<(Value, std::time::Duration)> {
    let bin = assert_cmd::cargo::cargo_bin("medrec");
    let mut cmd = std::process::Command::new(bin);
    cmd.env("XDG_CONFIG_HOME", e.root.join("config"))
        .env("TZ", "America/New_York")
        .env("XDG_CACHE_HOME", e.root.join("cache"))
        .env("HOME", &e.root)
        .env("PATH", &e.path)
        .env("MEDREC_KEYCHAIN_SERVICE", "piekstra.medrec.hermetic-tests")
        .env("MEDREC_VIEWER", "none")
        .env_remove("MEDREC_DRIVE_PROFILE");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .args(["--profile", "home", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "medrec-test", "version": "0"}}}),
    )
    .unwrap();
    rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    let mut answers = Vec::new();
    for id in 0..calls {
        let started = std::time::Instant::now();
        let r = rpc(
            &mut stdin,
            &mut stdout,
            json!({"jsonrpc": "2.0", "id": 2 + id, "method": "tools/call",
                   "params": {"name": SUMMARY, "arguments": {}}}),
        )
        .unwrap();
        answers.push((r, started.elapsed()));
    }
    drop(stdin);
    let _ = child.wait();
    answers
}

#[test]
fn a_drive_folders_keychain_dialog_nobody_answers_ends_the_call_with_auth() {
    let e = Env::new("keychain");
    e.ok(&[
        "config",
        "set",
        "folder",
        "gdrive:home-drive/1Synthetic_folder",
    ]);
    // A sealed entry in medrec's vault, so reading the sign-in needs the
    // vault's key; the test keychain holds none.
    let vault = e.root.join(".config/medrec/vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("another-entry.pkv"), b"sealed").unwrap();
    let log = e.root.join("keychain-reads");
    // The first read waits 5 s on a dialog; each call waits 2 s for it.
    let calls = call_summary(
        &e,
        &[
            ("MEDREC_TEST_KEYCHAIN_DELAY_SECS", "5"),
            ("MEDREC_TEST_KEYCHAIN_LOG", log.to_str().unwrap()),
            ("MEDREC_TEST_AUTH_WAIT_SECS", "2"),
        ],
        3,
    );
    // The first two calls end with `auth` while the dialog is open. The
    // second waited on the same dialog, never raising another.
    for (r, took) in &calls[..2] {
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert!(r.to_string().contains("Always Allow"), "{r}");
        assert!(*took < std::time::Duration::from_secs(4), "{took:?}");
    }
    // Answered during the third: there is no sign-in on this machine, so
    // the call says how to sign in.
    let (r, _) = &calls[2];
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(
        r.to_string()
            .contains("medrec drive login --drive-profile home-drive"),
        "{r}"
    );
    let reads = std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(reads, 1, "one read, which every call waited on");
    let _ = std::fs::remove_dir_all(&e.root);
}

const HEAR_VISIT: &str = "r_hearvisitaaaaaaaaaaa";
const HEAR_BILL: &str = "d_hearbillaaaaaaaaaaaa";

/// What a source gave holds an item private wherever it is: in the index's
/// views, its event, its bill, the search, each total of the household and
/// every answer, as the household's own mark does. Only that opens it.
#[test]
fn what_a_source_gave_is_private_everywhere() {
    let e = Env::new("given");
    let dir = fixture_household(&e, "given", &["index.json"]);
    let held: Value =
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    let mut open = held.clone();
    open["records"][0]
        .as_object_mut()
        .unwrap()
        .remove("given")
        .unwrap();
    let t = e.tools();
    let alex = h_id(&e, "Alex Testperson");
    let kinds = [
        "timeline",
        "events",
        "claims",
        "bills",
        "documents",
        "conditions",
        "results",
    ];
    // Everything the household can be shown of it, each answer fitting.
    let answers = || -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        let mut ask = |name: String, tool: &str, args: Value| {
            let r = call(&t, tool, args);
            assert!(!r.is_error(), "{tool}: {}", r.text());
            out.insert(name, assert_fits(&t, tool, &r).clone());
        };
        for kind in kinds {
            ask(kind.into(), RECORDS, json!({ "kind": kind }));
            let detailed = json!({"kind": kind, "response_format": "detailed"});
            ask(format!("{kind}, detailed"), RECORDS, detailed);
        }
        ask("search".into(), SEARCH, json!({"query": "professional"}));
        ask("bills, search".into(), SEARCH, json!({"query": "bill"}));
        ask("summary".into(), SUMMARY, json!({}));
        out
    };
    // The views a reader makes its pages and totals of, and what is private.
    let views = || -> (BTreeMap<String, Value>, Vec<String>, String) {
        e.ok(&["views", "write"]);
        let mut out = BTreeMap::new();
        for f in std::fs::read_dir(e.records().join("views").join(&alex)).unwrap() {
            let path = f.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            let (stem, ext) = (
                name.split('.').next().unwrap(),
                name.rsplit('.').next().unwrap(),
            );
            if ext == "json" {
                let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                out.insert(stem.to_string(), v);
            }
        }
        let private = out.remove("private").unwrap();
        // The history tells of each update, and a source's change is one
        // the household's mark is not.
        out.retain(|stem, _| !stem.starts_with("changes"));
        let of = ["records", "documents", "events"].iter();
        let ids = of.flat_map(|k| private[*k].as_object().into_iter().flatten());
        let ids = ids.map(|(id, _)| id.clone()).collect();
        (out, ids, private["records"][HEAR_VISIT].to_string())
    };
    let put = |v: &Value| std::fs::write(dir.join("index.json"), v.to_string()).unwrap();

    // With nothing given, it is the household's to see.
    put(&open);
    let (seen, (files, none, _)) = (answers(), views());
    assert!(none.is_empty(), "{none:?}");
    for kind in ["claims", "timeline", "search"] {
        assert!(seen[kind].to_string().contains(HEAR_VISIT), "{kind}");
    }
    for kind in ["bills", "documents", "timeline", "bills, search"] {
        assert!(seen[kind].to_string().contains(HEAR_BILL), "{kind}");
    }
    for name in [
        "bills",
        "documents",
        "events",
        "records-claim-0",
        "summary",
        "timeline-0",
    ] {
        assert!(files.contains_key(name), "{name}");
    }

    // The household's own mark: what private is, everywhere.
    e.ok(&["private", "mark", HEAR_VISIT]);
    let (marked, (marked_files, marked_ids, _)) = (answers(), views());
    e.ok(&["private", "reset", HEAR_VISIT]);
    assert_eq!(marked_ids.len(), 3, "{marked_ids:?}");
    assert_eq!((answers(), views().0), (seen.clone(), files.clone()));

    // What a source gave is the same, and no answer or view has it.
    put(&held);
    let (kept, (kept_files, kept_ids, why)) = (answers(), views());
    assert_eq!(kept, marked);
    assert_eq!(
        (kept_files.clone(), kept_ids.clone()),
        (marked_files, marked_ids)
    );
    assert_eq!(
        why,
        json!({"area": "mental_health", "from": "provider", "given": true}).to_string()
    );
    for (name, v) in kept.iter().chain(&kept_files) {
        assert!(!v.to_string().contains("Counseling"), "{name}");
    }
    for (name, v) in &kept {
        for id in &kept_ids {
            assert!(!v.to_string().contains(id.as_str()), "{name}: {id}");
        }
    }
    // Of the person, it is there, marked, with the values that stand.
    for (kind, id) in [("claims", HEAR_VISIT), ("bills", HEAR_BILL)] {
        let r = call(&t, RECORDS, json!({"kind": kind, "person": "Alex"}));
        let v = assert_fits(&t, RECORDS, &r).clone();
        let mut items = v["items"].as_array().unwrap().iter();
        let i = items.find(|i| i["id"] == id).unwrap();
        assert_eq!(i["private"], "mental_health", "{kind}");
        assert!(!v.to_string().contains("Counseling"), "{v}");
    }
    let list = e.ok(&["private", "list"]);
    let mut rows = list["items"].as_array().unwrap().iter();
    let row = rows.find(|i| i["id"] == HEAR_VISIT).unwrap();
    assert_eq!(
        (&row["from"], &row["given"]),
        (&json!("provider"), &json!(true))
    );

    // Only the household opens it.
    e.ok(&["private", "unmark", HEAR_VISIT]);
    let (opened, (opened_files, opened_ids, _)) = (answers(), views());
    assert!(opened_ids.is_empty(), "{opened_ids:?}");
    assert_eq!((opened, opened_files), (seen, files));
}

const ASKED_KINDS: [&str; 8] = [
    "timeline",
    "events",
    "claims",
    "bills",
    "documents",
    "conditions",
    "results",
    "tests",
];
const SUNLIGHT: &str = "r_sunlightaaaaaaaaaaaa";
const LEAFLET: &str = "d_leafletaaaaaaaaaaaaa";
/// What a child answers of themself at any age.
const ANY_AGE: [&str; 4] = [
    "r_safetyaaaaaaaaaaaaaa",
    "r_nervesaaaaaaaaaaaaaa",
    "r_checklistaaaaaaaaaaa",
    "r_smokeaaaaaaaaaaaaaaa",
];
/// The answers about substance use.
const USE: [&str; 5] = [
    "r_drinksaaaaaaaaaaaaaa",
    "r_drugsaaaaaaaaaaaaaaa",
    "r_smokeaaaaaaaaaaaaaaa",
    LEAVES,
    FORMERLY,
];
/// Conditions with a code for tobacco use, and one with another.
const LEAVES: &str = "r_leavesaaaaaaaaaaaaaa";
const FORMERLY: &str = "r_formerlyaaaaaaaaaaaa";
const ANKLE: &str = "r_ankleaaaaaaaaaaaaaaa";
/// A pharmacy claim of a private medicine, and one of another.
const CALM: &str = "r_calmfillaaaaaaaaaaaa";
const NOSE: &str = "r_nosefillaaaaaaaaaaaa";
/// What a grown person does, and the papers of it.
const GROWN: [&str; 12] = [
    "r_lowmoodaaaaaaaaaaaaa",
    "r_codedaaaaaaaaaaaaaaa",
    "r_worryaaaaaaaaaaaaaaa",
    "r_newparentaaaaaaaaaaa",
    "r_drinksaaaaaaaaaaaaaa",
    "r_drugsaaaaaaaaaaaaaaa",
    "r_askedaaaaaaaaaaaaaaa",
    "d_answersaaaaaaaaaaaaa",
    "d_sheetaaaaaaaaaaaaaaa",
    "r_piecesaaaaaaaaaaaaaa",
    "r_inneraaaaaaaaaaaaaaa",
    "r_pairaaaaaaaaaaaaaaaa",
];
/// A panel of one of them and of one that is none.
const MIXED: &str = "r_mixpanelaaaaaaaaaaaa";
/// The words each is named by, and some a search would find it by.
const NAMED: [&str; 14] = [
    "Patient health",
    "Example check-in",
    "First piece",
    "Second answer",
    "Example pair",
    "Total score",
    "GAD-7",
    "Postnatal",
    "Depression",
    "Beck",
    "DAST",
    "Alcohol",
    "Answers",
    "depression",
];

/// Every answer of the tools, of one person or of the household.
fn every_answer(t: &MedrecTools, person: Option<&str>) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let mut ask = |name: String, tool: &str, mut args: Value| {
        if let Some(p) = person {
            args["person"] = p.into();
        }
        let r = call(t, tool, args);
        assert!(!r.is_error(), "{tool}: {}", r.text());
        out.insert(name, assert_fits(t, tool, &r).clone());
    };
    for kind in ASKED_KINDS {
        for form in ["concise", "detailed"] {
            let args = json!({"kind": kind, "response_format": form, "limit": 50});
            ask(format!("{kind}, {form}"), RECORDS, args);
        }
    }
    // Words of theirs, and one that finds every result.
    for q in ["survey", "score", "risk", "use", "labs", "sunlight"] {
        ask(format!("search, {q}"), SEARCH, json!({"query": q}));
    }
    ask("summary".into(), SUMMARY, json!({}));
    out
}

/// A person's views by name, and their entry in `views.json`.
fn views_of(e: &Env, pid: &str) -> (BTreeMap<String, Value>, Value) {
    e.ok(&["views", "write"]);
    let mut out = BTreeMap::new();
    for f in std::fs::read_dir(e.records().join("views").join(pid)).unwrap() {
        let path = f.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        if name.ends_with(".json") {
            let v = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            out.insert(name.split('.').next().unwrap().to_string(), v);
        }
    }
    let all = std::fs::read(e.records().join("views/views.json")).unwrap();
    let all: Value = serde_json::from_slice(&all).unwrap();
    (out, all["people"][pid].clone())
}

/// A panel with no value is a heading, by what its source lists: no test and no
/// latest result, under another's name or with a flag too. It names no result
/// that is entered in error.
#[test]
fn a_heading_is_no_test_and_names_nothing_in_error() {
    let e = Env::new("headings");
    fixture_household(&e, "questionnaires", &["index.json"]);
    let alex = h_id(&e, "Alex Testperson");
    let path = e.records().join("Alex Testperson/index.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let records = v["records"].as_array_mut().unwrap();
    let one = records.iter().find(|r| r["id"] == SUNLIGHT).unwrap();
    let like = |name: &str, display: &str, day: &str| -> Value {
        let mut r = one.clone();
        r["id"] = format!("{:a<22}", format!("r_{name}")).into();
        (r["key"], r["date"], r["display"]) = (name.into(), day.into(), display.into());
        let path = format!("Robin Example/Records/north/Observation/{name}.json");
        r["provenance"][0]["raw_path"] = path.into();
        r
    };
    let panel = |name: &str, display: &str, day: &str, of: &[&str]| -> Value {
        let mut r = like(name, display, day);
        r["fields"].as_object_mut().unwrap().remove("value");
        let files: Vec<String> = of.iter().map(|n| format!("Observation/{n}.json")).collect();
        let path = r["provenance"][0]["raw_path"].as_str().unwrap();
        r["lists"] = json!({ path: files });
        r
    };
    let mut wrong = like("wrong", "Example wrong level", "2024-08-01");
    wrong["status"] = "entered-in-error".into();
    let mut flagged = panel(
        "levels",
        "Example levels",
        "2024-08-02",
        &["sunlight", "wrong"],
    );
    flagged["fields"]["interpretation"] = "H".into();
    let sum = like("levelsum", "Example levels", "2024-08-01");
    let emptied = panel("emptied", "Example emptied", "2024-08-03", &["wrong"]);
    let ids = [&wrong, &flagged, &sum, &emptied].map(|r| r["id"].as_str().unwrap().to_string());
    let [wrong_id, flagged_id, sum_id, emptied_id] = ids;
    records.extend([wrong, flagged, sum, emptied]);
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let raw = e.records().join("Robin Example/Records/north/Observation");
    std::fs::create_dir_all(raw).unwrap();
    assert_eq!(e.ok(&["reindex"])["links_updated"], 1);

    let t = e.tools();
    let own = every_answer(&t, Some("Alex"));
    let rows = |answer: &str| own[answer]["items"].as_array().unwrap().clone();
    let of = |rows: &[Value], id: &str| rows.iter().find(|r| r["id"] == id).cloned();
    let listed = rows("results, detailed");
    let row = of(&listed, &flagged_id).unwrap();
    assert_eq!(
        (&row["detail"], &row["flag"]),
        (&json!("panel"), &json!("H"))
    );
    assert_eq!(row["fields"]["members"], json!([SUNLIGHT]), "{row}");
    let row = of(&listed, &emptied_id).unwrap();
    assert_eq!(row["detail"], "panel", "{row}");
    assert!(row["fields"].get("members").is_none(), "{row}");
    let tests = rows("tests, detailed");
    let row = of(&tests, &sum_id).unwrap();
    assert_eq!(row["results"], 1, "{row}");
    assert!(of(&tests, &flagged_id).is_none() && of(&tests, &emptied_id).is_none());
    let listed = e.ok(&["timeline", "--person", "Alex"]);
    let listed = listed["items"].as_array().unwrap();
    let detail = |id: &str| of(listed, id).unwrap()["detail"].clone();
    assert_eq!(
        (detail(&flagged_id), detail(&emptied_id)),
        (json!("panel (H)"), json!("panel"))
    );
    let listed = e.ok(&["results", "--person", "Alex"]);
    let row = of(listed["items"].as_array().unwrap(), &flagged_id).unwrap();
    assert_eq!(row["detail"], "panel (H)", "{row}");
    let row = of(&rows("timeline, detailed"), &flagged_id).unwrap();
    assert_eq!(row["detail"], "panel (H)", "{row}");
    for id in [&flagged_id, &emptied_id] {
        let shown = e.ok(&["records", "show", id]).to_string();
        assert!(!shown.contains(&wrong_id), "{shown}");
    }

    // The views: the records say what is a heading, and no test is one.
    let (files, _) = views_of(&e, &alex);
    let shards: Vec<&Value> = (files.iter())
        .filter(|(name, _)| name.starts_with("records-result"))
        .flat_map(|(_, v)| v.as_array().unwrap())
        .collect();
    let heads = shards.iter().filter(|r| r["heading"] == true);
    let heads: BTreeSet<&str> = heads.map(|r| r["id"].as_str().unwrap()).collect();
    let want = [flagged_id.as_str(), &emptied_id, GROWN[11], MIXED];
    assert_eq!(heads, BTreeSet::from(want));
    // So does private.json of those that are private.
    let private = files["private"]["records"].as_object().unwrap();
    let said: BTreeSet<&str> = (private.iter())
        .filter(|(_, v)| v.get("heading").is_some_and(|h| *h == true))
        .map(|(id, _)| id.as_str())
        .collect();
    assert!(!said.is_empty() && said.len() < private.len());
    assert!(said.is_subset(&heads));
    let unsaid = private.keys().filter(|id| !said.contains(id.as_str()));
    assert!(unsaid.into_iter().all(|id| !heads.contains(id.as_str())));
    assert!(!shards
        .iter()
        .any(|r| r["fields"]["members"].to_string().contains(&wrong_id)));
    let entries = files["tests"].as_array().unwrap().iter();
    let entries: usize = entries
        .map(|s| s["entries"].as_array().unwrap().len())
        .sum();
    assert_eq!(entries, shards.len() - want.len() - 1);
    assert!(!files["summary"]["latest_results"]
        .to_string()
        .contains("Example emptied"));
    let _ = std::fs::remove_dir_all(&e.root);
}

/// The answers of a questionnaire are private, one test for each area: in the
/// index's views, events, search, latest results, totals and every tool's
/// answer about the household. Of the person they are there, marked.
#[test]
fn what_a_questionnaire_asks_is_private_everywhere() {
    let mental: Vec<&str> = ANY_AGE
        .into_iter()
        .chain(GROWN)
        .chain([CALM])
        .filter(|id| !USE.contains(id))
        .collect();
    let e = Env::new("asked");
    fixture_household(&e, "questionnaires", &["index.json"]);
    let t = e.tools();
    let alex = h_id(&e, "Alex Testperson");
    let shared = every_answer(&t, None);
    let own = every_answer(&t, Some("Alex"));
    let (files, entry) = views_of(&e, &alex);
    assert!(entry.get("about_another").is_none(), "{entry}");
    for (area, ids) in [("mental_health", mental), ("substance_use", USE.to_vec())] {
        for id in ids {
            let of = if id.starts_with("r_") {
                "records"
            } else {
                "documents"
            };
            let why = &files["private"][of][id];
            assert_eq!(why["area"], area, "{id}");
            for (name, v) in &shared {
                assert!(!v.to_string().contains(id), "{name}: {id}");
            }
            let mut listed = own["timeline, detailed"]["items"]
                .as_array()
                .unwrap()
                .iter();
            let row = listed.find(|i| i["id"] == id).unwrap();
            assert_eq!(row["private"], area, "{id}");
        }
    }
    // What is none is the household's to see.
    for kind in ["results", "tests", "timeline"] {
        let v = &shared[&format!("{kind}, concise")];
        assert!(v.to_string().contains("sunlight"), "{kind}: {v}");
    }
    assert!(shared["search, survey"].to_string().contains(SUNLIGHT));
    // A claim is found by its words, not by the ids of its results.
    let found = shared["search, sunlight"]["items"].as_array().unwrap();
    assert!(found.iter().any(|i| i["id"] == SUNLIGHT), "{found:?}");
    assert!(
        found.iter().all(|i| i["id"] != "r_seenvisitaaaaaaaaaaa"),
        "{found:?}"
    );
    let hay = &view_bytes(&e, &alex)["search-hay-0.bin"];
    let hay = String::from_utf8_lossy(hay);
    assert!(hay.contains("Example sunlight index"));
    for id in [SUNLIGHT, USE[1], GROWN[2]] {
        assert!(!hay.contains(id), "{id}");
    }
    for kind in ["conditions", "timeline"] {
        let v = &shared[&format!("{kind}, concise")];
        assert!(v.to_string().contains(ANKLE), "{kind}: {v}");
    }
    for id in [LEAVES, FORMERLY] {
        assert_eq!(files["private"]["records"][id]["from"], "code", "{id}");
    }
    // A panel of both is there, without the private one, and is no test.
    assert_eq!(files["private"]["records"][GROWN[11]]["from"], "members");
    for (v, all, members) in [
        (&shared, &shared, json!([SUNLIGHT])),
        (&own, &own, json!([SUNLIGHT, USE[1]])),
    ] {
        let listed = v["results, detailed"]["items"].as_array().unwrap();
        let row = listed.iter().find(|i| i["id"] == MIXED).unwrap();
        assert_eq!(row["detail"], "panel", "{row}");
        assert_eq!(row["fields"]["members"], members, "{row}");
        for kind in ["tests, concise", "summary"] {
            assert!(!all[kind].to_string().contains("Example mixed"), "{kind}");
        }
    }
    assert!(!files["summary"].to_string().contains("Example mixed"));
    // The names of the records that list a paper, and whose they are.
    let papers = files["documents"].as_array().unwrap();
    let paper = papers.iter().find(|d| d["id"] == GROWN[7]).unwrap();
    assert_eq!(paper["linked"], json!(["Depression screening"]));
    assert_eq!(paper["linked_ids"], json!([GROWN[6]]));
    for v in shared.values() {
        for word in NAMED {
            assert!(!v.to_string().contains(word), "{word}: {v}");
        }
    }
    for v in shared.values() {
        for word in ["Buspirone", "moking", "PTSD", "Suicide", "Anxiety"] {
            assert!(!v.to_string().contains(word), "{word}: {v}");
        }
    }
    assert!(shared["events, concise"].to_string().contains("Cetirizine"));
    // A visit or a claim it is of is, without it.
    let events = files["events"]["events"].as_array().unwrap();
    let event_of = |id: &str| -> &Value {
        let mut of = events.iter();
        of.find(|x| x["members"].to_string().contains(id)).unwrap()
    };
    let (id, of) = (GROWN[0], "r_checkupaaaaaaaaaaaaa");
    let event = event_of(of);
    assert!(event["members"].to_string().contains(id), "{event}");
    let eid = event["id"].as_str().unwrap();
    assert!(files["private"]["events"].get(eid).is_none(), "{eid}");
    let row = |v: &Value, id: &str| {
        let mut rows = v["items"].as_array().unwrap().iter();
        rows.find(|i| i["id"] == id).unwrap().clone()
    };
    let by_id = call(&t, RECORDS, json!({"kind": "events", "id": eid}));
    let by_id = assert_fits(&t, RECORDS, &by_id).clone();
    for v in [&shared["events, detailed"], &by_id] {
        let row = row(v, eid);
        let members = row["fields"]["members"].as_array().unwrap();
        assert!(row["fields"].get("private_members").is_none(), "{row}");
        assert!(members.iter().any(|m| m["record"] == of), "{row}");
        assert!(!row.to_string().contains(id), "{row}");
    }
    let whole = row(&own["events, detailed"], eid);
    assert!(whole["fields"]["members"].to_string().contains(id));
    assert!(whole["fields"].get("private_members").is_none(), "{whole}");
    // So with the results a claim is linked to.
    for (claim, all, open) in [
        ("r_hearvisitaaaaaaaaaaa", json!([GROWN[2]]), Value::Null),
        (
            "r_seenvisitaaaaaaaaaaa",
            json!([USE[1], SUNLIGHT]),
            json!([SUNLIGHT]),
        ),
    ] {
        let of = |v: &Value| row(v, claim)["fields"]["results"].clone();
        assert_eq!(of(&own["claims, detailed"]), all, "{claim}");
        assert_eq!(of(&shared["claims, detailed"]), open, "{claim}");
        let of = |v: &Value| row(v, claim)["fields"]["items"][0]["records"].clone();
        assert_eq!(of(&own["claims, detailed"]), all, "{claim}");
        assert_eq!(of(&shared["claims, detailed"]), open, "{claim}");
    }
    // A private one, asked for by its id, has all of its.
    let fill = event_of(CALM)["id"].as_str().unwrap();
    let r = call(&t, RECORDS, json!({"kind": "events", "id": fill}));
    let v = assert_fits(&t, RECORDS, &r);
    assert_eq!(v["items"][0]["private"], "mental_health", "{v}");
    assert!(v["items"][0]["fields"]["members"]
        .to_string()
        .contains(CALM));
    for id in [CALM, NOSE] {
        let of = files["private"]["records"].get(id);
        assert_eq!(of.is_some(), id == CALM, "{id}");
    }
    assert_eq!(files["private"]["records"][CALM]["from"], "medicine");
    // Only the household opens one.
    e.ok(&["private", "unmark", GROWN[0]]);
    let v = &every_answer(&t, None)["results, concise"];
    assert!(v.to_string().contains(GROWN[0]), "{v}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Each open item of the parts fixture with a private part, and what is said of
/// it in its place.
const PARTS: [(&str, &str); 10] = [
    ("r_mixedaaaaaaaaaaaaaaa", "services not shown"),
    ("r_checksaaaaaaaaaaaaaa", "services not shown"),
    ("r_notedaaaaaaaaaaaaaaa", "services not shown"),
    ("r_roomsaaaaaaaaaaaaaaa", "services not shown"),
    ("r_uncountedaaaaaaaaaaa", "services not shown"),
    (
        "r_secondaaaaaaaaaaaaaa",
        "diagnoses and payer notes not shown",
    ),
    ("r_beforeaaaaaaaaaaaaaa", "services not shown"),
    (ACCOUNT, "lines not shown"),
    (EXPLAINED, "lines not shown"),
    (AFTERWARD, "lines not shown"),
];
const ACCOUNT: &str = "d_accountaaaaaaaaaaaaa";
const EXPLAINED: &str = "d_explainedaaaaaaaaaaa";
/// A paper that charges for nothing.
const AFTERWARD: &str = "d_afterwardaaaaaaaaaaa";
/// The words of them, each of which is in an answer about the person.
const PRIVATE_WORDS: [&str; 9] = [
    "Quick feelings form",
    "96127",
    "Depression screening",
    "Psychotherapy is paid apart",
    "Group hour",
    "0900",
    "Tobacco counseling",
    "F41.1",
    "Behavioral health is paid apart",
];
/// What only services make private, and a paper by its file's name.
const BY_SERVICES: [&str; 5] = [
    "r_everyaaaaaaaaaaaaaaa",
    "r_waseveryaaaaaaaaaaaa",
    "r_nolinesaaaaaaaaaaaaa",
    "r_talkaaaaaaaaaaaaaaaa",
    "r_implantaaaaaaaaaaaaa",
];
const BY_NAME: &str = "d_unnamedaaaaaaaaaaaaa";
/// Two claims with a private test: one with another test beside it.
const LABS: [&str; 2] = ["r_labbedaaaaaaaaaaaaaa", "r_labbothaaaaaaaaaaaaa"];

/// The parts fixture's person, and their id.
fn parts_household(tag: &str) -> (Env, String) {
    let e = Env::new(tag);
    fixture_household(&e, "parts", &["index.json", "text.json"]);
    let alex = h_id(&e, "Alex Testperson");
    (e, alex)
}

fn row_of(v: &Value, id: &str) -> Value {
    let mut rows = v["items"].as_array().unwrap().iter();
    rows.find(|i| i["id"] == id).unwrap_or(&Value::Null).clone()
}

/// A claim all of whose services say an area, one with none by its own name, a
/// procedure by its number or its name, and a paper by the name its file came
/// with are private in every answer and view.
#[test]
fn what_services_say_makes_claims_and_procedures_private() {
    let (e, alex) = parts_household("services");
    let t = e.tools();
    let shared = every_answer(&t, None);
    let own = every_answer(&t, Some("Alex"));
    let (files, _) = views_of(&e, &alex);
    for id in BY_SERVICES {
        let why = &files["private"]["records"][id];
        assert_eq!(why["from"], "service", "{id}: {why}");
        let area = match id {
            "r_implantaaaaaaaaaaaaa" => "reproductive",
            _ => "mental_health",
        };
        assert_eq!(why["area"], area, "{id}");
        // Where only what it gave says so, it is told apart.
        assert_eq!(why["given"] == true, id == BY_SERVICES[1], "{id}");
        let row = row_of(&own["timeline, detailed"], id);
        assert_eq!(row["private"], area, "{id}: {row}");
    }
    let why = &files["private"]["documents"][BY_NAME];
    assert_eq!(*why, json!({"area": "mental_health", "from": "words"}));
    for id in BY_SERVICES.iter().chain([&BY_NAME]) {
        for (name, v) in &shared {
            assert!(!v.to_string().contains(id), "{name}: {id}");
        }
    }
    for (name, v) in &shared {
        for word in ["Anxiety", "ontraceptive", "Sample hour", "G0444", "session"] {
            assert!(!v.to_string().contains(word), "{name}: {word}");
        }
    }
    // Each in the event it is all of.
    let events = files["events"]["events"].as_array().unwrap();
    for id in &BY_SERVICES[..3] {
        let mut events = events.iter();
        let event = events.find(|x| x["members"].to_string().contains(id));
        let eid = event.unwrap()["id"].as_str().unwrap();
        let why = &files["private"]["events"][eid];
        assert_eq!(why["from"], "members", "{id}");
    }
    // What says nothing is the household's to see.
    for id in ["r_plainaaaaaaaaaaaaaaa", "r_stitchesaaaaaaaaaaaa"] {
        assert!(files["private"]["records"].get(id).is_none(), "{id}");
        let row = row_of(&shared["timeline, concise"], id);
        assert_eq!(row["id"], id);
        assert!(row.get("not_shown").is_none(), "{row}");
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A pharmacy claim is a fill of the medicine it names, which every answer says
/// is from a claim. It makes no medicine, and what is private of it is shown to
/// no household.
#[test]
fn a_pharmacy_claim_is_a_fill_of_a_medicine_ended_by_its_date() {
    let e = Env::new("claim-fills");
    fixture_household(&e, "fills", &["index.json"]);
    let alex = h_id(&e, "Alex Testperson");
    e.ok(&["views", "write"]);
    let t = e.tools();
    let ended = |person: Option<&str>, id: &str| -> Value {
        let mut args = json!({"kind": "medications", "limit": 50});
        if let Some(p) = person {
            args["person"] = p.into();
        }
        let v = assert_fits(&t, RECORDS, &call(&t, RECORDS, args)).clone();
        row_of(&v, id)["standing"].clone()
    };
    let says = |filled: &str| {
        json!(format!(
            "ended by its date 2024-03-31 (prescription){filled}"
        ))
    };
    let capsule = "r_capsuleaaaaaaaaaaaaa";
    let package = "r_packageaaaaaaaaaaaaa";
    assert_eq!(
        ended(Some("Alex"), capsule),
        says(", filled 2024-06-07 (from a claim)")
    );
    for (id, day) in [
        ("r_tabletaaaaaaaaaaaaaa", "2024-05-07"),
        ("r_dropsaaaaaaaaaaaaaaa", "2024-05-09"),
        ("r_syrupaaaaaaaaaaaaaaa", "2024-05-10"),
    ] {
        let want = says(&format!(", filled {day} (from a claim)"));
        assert_eq!(ended(None, id), want, "{id}");
    }
    // A claim the plan denied, of which the household paid nothing (05-15) or
    // a share of nothing (05-16), is no fill.
    let lotion = "r_lotionaaaaaaaaaaaaaa";
    let want = says(", filled 2024-05-14 (from a claim)");
    assert_eq!(ended(Some("Alex"), lotion), want);
    // A fill the pharmacy cancelled on the claim's day gave nothing; the
    // claim's is the fill.
    let gel = "r_gelaaaaaaaaaaaaaaaaa";
    let want = says(", filled 2024-05-20 (from a claim)");
    assert_eq!(ended(Some("Alex"), gel), want);
    // A claim of a drug there is no medicine of makes none.
    let v = call(
        &t,
        RECORDS,
        json!({"kind": "medications", "person": "Alex", "limit": 50}),
    );
    let v = assert_fits(&t, RECORDS, &v).clone();
    for i in v["items"].as_array().unwrap() {
        assert!(!i.to_string().contains("Example ointment"), "{i}");
        assert!(!i["id"].as_str().unwrap().contains("nomedicine"), "{i}");
    }
    // What is private is no fill where the household is asked of.
    e.ok(&["private", "mark", package]);
    let shared = ended(None, capsule);
    assert_eq!(shared, says(", filled 2024-05-06 (from a claim)"));
    e.ok(&["private", "mark", "r_codedaaaaaaaaaaaaaaa"]);
    assert_eq!(ended(None, capsule), says(", filled 2024-04-05"));
    assert_eq!(
        ended(Some("Alex"), capsule),
        says(", filled 2024-06-07 (from a claim)")
    );
    // The views have it, and say which are from a claim.
    let (files, _) = views_of(&e, &alex);
    assert_eq!(
        files["standing"]["records"][capsule]["filled"],
        json!([
            {"record": package, "date": "2024-06-07", "from_claim": true},
            {"record": "r_codedaaaaaaaaaaaaaaa", "date": "2024-05-06", "from_claim": true},
            {"record": "r_capsulefillaaaaaaaaa", "date": "2024-04-05"}
        ])
    );
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A claim line's vaccine, by its own CVX code or by CDC's tables kept on the
/// person's word, is an immunization from a claim in every answer and view,
/// with its claim's id, so private as its claim is. None is listed where a
/// record has that vaccine and day.
#[test]
fn a_claims_vaccine_is_an_immunization_from_a_claim() {
    let e = Env::new("claim-vaccines");
    fixture_household(&e, "vaccines", &["index.json"]);
    let alex = h_id(&e, "Alex Testperson");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vaccines");
    let id = |name: &str| format!("{:a<22}", format!("r_{name}"));
    let shots = |t: &MedrecTools, person: Option<&str>| -> Vec<Value> {
        let mut args = json!({"kind": "immunizations", "limit": 50});
        if let Some(p) = person {
            args["person"] = p.into();
        }
        let v = assert_fits(t, RECORDS, &call(t, RECORDS, args)).clone();
        v["items"].as_array().unwrap().clone()
    };
    let ids = |items: &[Value]| -> Vec<String> {
        let each = items.iter().map(|i| i["id"].as_str().unwrap().to_string());
        each.collect()
    };
    let t = e.tools();

    // With no table, a line's own CVX code alone. An answer that names the
    // person leaves nothing out of a claim, so it has the vaccine of `mixed`'s
    // private line.
    assert_eq!(
        ids(&shots(&t, Some("Alex"))),
        [id("untitled"), id("mixed"), id("cvxline"), id("flushot")]
    );

    // CDC's files have no version: one that is not the recorded file is
    // refused, with its SHA-256, and kept on the person's word.
    for (table, file) in [("cvx", "cvx.txt"), ("cpt-cvx", "cpt.txt")] {
        let path = fixtures.join(file);
        let sha = medrec::hash::sha256_hex(&std::fs::read(&path).unwrap());
        let path = path.to_str().unwrap();
        let out = e.run(&["tables", "fetch", table, "--file", path]);
        assert_eq!(out.status.code(), Some(6), "{table}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(&format!("--accept {sha}")), "{said}");
        let kept = e.ok(&["tables", "fetch", table, "--file", path, "--accept", &sha]);
        assert_eq!(kept["items"][0]["accepted"], true, "{kept}");
    }
    let listed = e.ok(&["tables", "list"]);
    let rows = listed["items"].as_array().unwrap();
    let row = |table: &str| rows.iter().find(|r| r["id"] == table).unwrap().clone();
    assert_eq!(
        (row("cvx")["state"].clone(), row("cvx")["accepted"].clone()),
        (json!("ready"), json!(true))
    );
    assert_eq!(row("cpt-cvx")["date"], "2025-02-03");

    // By CDC's tables: the pharmacy's, the lines' own, and the one of two
    // vaccines; not the clinic's (a record has it), the immune globulin, the
    // denied one, nor the cancelled one.
    let items = shots(&t, Some("Alex"));
    let want = [
        id("pharmacyflu"),
        id("untitled"),
        id("mixed"),
        id("twovaccines"),
        id("cvxline"),
        id("flushot"),
    ];
    assert_eq!(ids(&items), want);
    for i in &items[..5] {
        assert_eq!(i["kind"], "immunization", "{i}");
        assert_eq!(i["detail"], "from a claim", "{i}");
    }
    assert!(items[5].get("detail").is_none(), "{}", items[5]);
    assert_eq!(items[0]["title"], "SAMPLE VACCINE A");
    assert_eq!(
        (items[0]["date"].clone(), items[0]["code"].clone()),
        (json!("2025-10-02"), json!("900"))
    );
    assert!(items[3].get("code").is_none(), "{}", items[3]);
    let detailed = call(
        &t,
        RECORDS,
        json!({"kind": "immunizations", "person": "Alex", "response_format": "detailed", "limit": 50}),
    );
    let detailed = assert_fits(&t, RECORDS, &detailed).clone();
    assert_eq!(detailed["items"][3]["fields"]["cvx"], json!(["900", "902"]));

    // The summary: each on a line of its own.
    let s = call(&t, SUMMARY, json!({"person": "Alex"}));
    let s = assert_fits(&t, SUMMARY, &s).clone();
    let sections = s["summary"]["sections"].as_array().unwrap();
    let shots_line = sections
        .iter()
        .find(|x| x["section"] == "immunizations")
        .unwrap();
    let lines = shots_line["items"].as_array().unwrap();
    assert_eq!(ids(lines), want);
    let details: Vec<&str> = lines
        .iter()
        .map(|l| l["detail"].as_str().unwrap())
        .collect();
    assert_eq!(&details[..5], ["from a claim"; 5]);
    assert_eq!(details[5], "1 dose on file");

    // The views, as a machine with the tables writes them: with no vaccine of
    // a line private.json leaves out, which a reader could not leave out on a
    // shared screen.
    let (files, _) = views_of(&e, &alex);
    let summary = &files["summary"]["immunizations"]["items"];
    let from: Vec<bool> = summary
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["from_claim"] == true)
        .collect();
    assert_eq!(from, [true, true, true, true, false]);
    let shards: Vec<&Value> = files
        .iter()
        .filter(|(k, _)| k.starts_with("records-immunization-"))
        .flat_map(|(_, v)| v.as_array().unwrap())
        .collect();
    assert_eq!(shards.len(), 5);
    assert!(shards.iter().all(|v| v["id"] != id("mixed").as_str()));
    // `untitled`'s vaccine is named as its claim is shown without its private
    // line, in both views.
    for v in shards.iter().copied().chain(summary.as_array().unwrap()) {
        assert!(!v.to_string().contains("counseling"), "{v}");
    }
    assert_eq!(files["private"]["parts"][id("mixed")]["lines"], json!([0]));
    assert_eq!(
        shards
            .iter()
            .filter(|v| v["fields"]["from_claim"] == true)
            .count(),
        4
    );
    // The command lists them too.
    let cli = e.ok(&["immunizations", "--person", "Alex"]);
    assert_eq!(ids(cli["items"].as_array().unwrap()), want);

    // Private as its claim is: shown to no household, and marked for the person.
    e.ok(&["private", "mark", &id("twovaccines")]);
    let shared = ids(&shots(&t, None));
    assert!(!shared.contains(&id("twovaccines")), "{shared:?}");
    // An answer about the whole household leaves the private line out.
    assert!(!shared.contains(&id("mixed")), "{shared:?}");
    assert!(shared.contains(&id("pharmacyflu")), "{shared:?}");
    let own = shots(&t, Some("Alex"));
    let held = own
        .iter()
        .find(|i| i["id"] == id("twovaccines").as_str())
        .unwrap();
    assert!(held["private"].is_string(), "{held}");
    let s = call(&t, SUMMARY, json!({"person": "Alex"}));
    let s = assert_fits(&t, SUMMARY, &s).clone();
    let line = s["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["section"] == "immunizations")
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id("twovaccines").as_str())
        .unwrap()
        .clone();
    assert!(line["private"].is_string(), "{line}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// An item that prints a clinician is private where a paper of the person's
/// names them beside a practice or a credential of an area, or where they are
/// of the day of such a practice's paper, or linked to it by such days, in every
/// answer and view; only the household opens it, item by item or the clinician.
#[test]
fn a_clinician_a_paper_names_makes_claims_private_everywhere() {
    // Each held item, and what ties its clinician.
    const HELD: [(&str, Option<&str>); 12] = [
        ("r_byorgaaaaaaaaaaaaaaa", None),
        ("r_bytitleaaaaaaaaaaaaa", None),
        ("r_billedaaaaaaaaaaaaaa", Some("linked")),
        ("r_lateraaaaaaaaaaaaaaa", Some("linked")),
        ("r_sharedaaaaaaaaaaaaaa", Some("day")),
        ("r_sharedbaaaaaaaaaaaaa", Some("day")),
        ("r_visitaaaaaaaaaaaaaaa", None),
        ("r_refillaaaaaaaaaaaaaa", None),
        ("r_procedureaaaaaaaaaaa", None),
        ("r_readingaaaaaaaaaaaaa", None),
        ("r_summaryaaaaaaaaaaaaa", None),
        ("r_vaccineaaaaaaaaaaaaa", None),
    ];
    const CLAIMS: usize = 6;
    let e = Env::new("clinicians");
    let dir = fixture_household(&e, "clinicians", &["index.json"]);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    let t = e.tools();
    let names = [
        "K PLACEHOLDER",
        "EXAMPLETON",
        "Kim Placeholder",
        "Exampleton",
        "SAMPLETON",
        "R SPECIMEN",
        "T FILLER",
        "PLACEHOLDER, KIM",
        "K Placeholder",
    ];
    let shared = || -> Vec<String> {
        let each = every_answer(&t, None).into_values();
        each.map(|v| v.to_string()).collect()
    };
    let (files, _) = views_of(&e, &alex);
    let why = |learned: Option<&str>| {
        let mut why = json!({"area": "mental_health", "from": "clinician"});
        if let Some(l) = learned {
            why["learned"] = l.into();
        }
        why
    };
    let events = |files: &BTreeMap<String, Value>, id: &str| -> Value {
        let events = files["events"]["events"].as_array().unwrap().clone();
        let mut of = events.iter();
        let event = of.find(|x| x["members"].to_string().contains(id)).unwrap();
        files["private"]["events"][event["id"].as_str().unwrap()].clone()
    };
    let own = every_answer(&t, Some("Alex"));
    for (id, learned) in HELD {
        assert_eq!(files["private"]["records"][id], why(learned), "{id}");
        assert!(!shared().iter().any(|v| v.contains(id)), "{id}");
    }
    for (id, _) in &HELD[..CLAIMS] {
        assert_eq!(events(&files, id)["from"], "members", "{id}");
        let row = row_of(&own["timeline, detailed"], id);
        assert_eq!(row["private"], "mental_health", "{id}: {row}");
    }
    for name in names {
        assert!(!shared().iter().any(|v| v.contains(name)), "{name}");
    }
    // Another initial is another clinician's, and one of a shared day is held
    // on that day alone: both are the household's to see.
    for open in ["r_anotheraaaaaaaaaaaaa", "r_specimenaaaaaaaaaaaa"] {
        assert!(files["private"]["records"].get(open).is_none(), "{open}");
        assert!(shared().iter().any(|v| v.contains(open)), "{open}");
    }

    // A dry run counts them apart.
    e.ok(&["views", "write"]);
    view_before(&e, &alex, "private.json", |v| {
        for list in ["records", "events"] {
            let map = v[list].as_object_mut().unwrap();
            let by = ["clinician", "members"];
            map.retain(|_, why| by.iter().all(|from| why["from"] != *from));
        }
        true
    });
    let private = changes_of(&e, &alex)["private"].clone();
    let kinds = json!({
        "claim": 6, "encounter": 1, "medication": 1, "procedure": 1,
        "result": 1, "report": 1, "immunization": 1
    });
    assert_eq!(private["clinician"], kinds, "{private}");
    assert_eq!(private["added_by"]["clinician"], 12, "{private}");
    assert_eq!(private["clinician_day"], 2);
    assert_eq!(private["clinician_linked"], 2);
    assert_eq!(private["clinician_performer"], 3);

    // Only the household opens it: one item,
    let first = HELD[0].0;
    e.ok(&["private", "unmark", first]);
    let (files, _) = views_of(&e, &alex);
    assert!(files["private"]["records"].get(first).is_none());
    assert!(events(&files, first).is_null());
    assert!(shared().iter().any(|v| v.contains(first)));
    for (id, _) in &HELD[1..] {
        assert!(!shared().iter().any(|v| v.contains(id)), "{id}");
    }
    // or a clinician, whatever ties them, and only at the Mac.
    let (billed, later) = (HELD[2].0, HELD[3].0);
    let did = e.ok(&["private", "unmark", later, "--clinician"]);
    assert_eq!(did["status"], "recorded", "{did}");
    assert_eq!(
        (did["opened"].clone(), did["held"].clone()),
        (json!(4), json!(0))
    );
    let (files, _) = views_of(&e, &alex);
    for id in [billed, later] {
        assert!(files["private"]["records"].get(id).is_none(), "{id}");
        assert!(shared().iter().any(|v| v.contains(id)), "{id}");
    }
    let marks = std::fs::read_to_string(dir.join("marks.json")).unwrap();
    let marks: Value = serde_json::from_str(&marks).unwrap();
    let people = json!([{"surname": "SAMPLETON", "initial": "E"}]);
    assert_eq!(marks["clinicians"].as_array().unwrap().len(), 1);
    assert_eq!(marks["clinicians"][0]["printed"], "SAMPLETON, ED");
    assert_eq!(marks["clinicians"][0]["people"], people);
    assert_eq!(marks["clinicians"][0]["item"], later);
    let list = e.ok(&["private", "list"]);
    assert_eq!(list["clinicians_opened"][0]["clinician"], "SAMPLETON, ED");
    assert_eq!(list["clinicians_opened"][0]["item"], later);
    let row = |id: &str| {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
    };
    assert_eq!(row(HELD[4].0).unwrap()["learned"], "day");
    // A record that shows its clinician no more, or is entered in error, shows
    // the mark's name no more.
    let path = dir.join("index.json");
    let was = std::fs::read(&path).unwrap();
    for change in ["provider", "error"] {
        let mut v: Value = serde_json::from_slice(&was).unwrap();
        let list = v["records"].as_array_mut().unwrap();
        let r = list.iter_mut().find(|x| x["id"] == later).unwrap();
        if change == "provider" {
            r["fields"]["provider"] = "Example Walk-in".into();
            r["display"] = "Sample visit \u{b7} Example Walk-in".into();
        } else {
            let of = r["provenance"][0]["raw_path"].clone();
            r["words"] = json!([{"raw_path": of, "status": "entered-in-error"}]);
        }
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        let list = e.ok(&["private", "list"]);
        let row = &list["clinicians_opened"][0];
        assert_eq!(
            (&row["clinician"], &row["given"]),
            (&Value::Null, &json!(true)),
            "{change}"
        );
        assert!(
            !list["clinicians_opened"].to_string().contains("SAMPLETON"),
            "{change}"
        );
    }
    std::fs::write(&path, &was).unwrap();
    let again = e.ok(&["private", "unmark", later, "--clinician"]);
    assert_eq!(again["status"], "unchanged");
    let back = e.ok(&["private", "reset", billed, "--clinician"]);
    assert_eq!(
        (back["opened"].clone(), back["held"].clone()),
        (json!(0), json!(4))
    );
    let (files, _) = views_of(&e, &alex);
    for (id, learned) in &HELD[2..4] {
        assert_eq!(files["private"]["records"][id], why(*learned), "{id}");
    }
    // Of an item no clinician holds, or one that prints none, it is refused.
    for (id, code) in [
        ("r_anotheraaaaaaaaaaaaa", 2),
        ("d_billaaaaaaaaaaaaaaaa", 2),
        ("r_nosuchrecordaaaaaaaa", 4),
    ] {
        let out = e.run(&["--json", "private", "unmark", id, "--clinician"]);
        assert_eq!(out.status.code(), Some(code), "{id}");
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// The practice of a bill of the only clinician of its day holds their other
/// claims, whatever its source makes of the bill, or of the claim, after. A
/// second clinician's claim of that day ends that, and a second day that both
/// the bill's practice and the clinician have restores it.
#[test]
fn a_practice_a_bill_told_of_holds_claims_whatever_becomes_of_it() {
    let e = Env::new("clinician-bill");
    let dir = fixture_household(&e, "clinicians", &["index.json"]);
    let alex = h_id(&e, "Alex Testperson");
    let t = e.tools();
    let path = dir.join("index.json");
    let was = std::fs::read(&path).unwrap();
    let later = "r_lateraaaaaaaaaaaaaaa";
    // With the bill and its claim as `change` has them, and the claims and
    // papers `more`; `held` is whether the later claim is.
    let after_with =
        |change: &dyn Fn(&mut Value, &mut Value), more: &[Value], held: bool| -> Value {
            let mut v: Value = serde_json::from_slice(&was).unwrap();
            for x in more {
                let list = if x["id"].as_str().unwrap().starts_with("d_") {
                    "documents"
                } else {
                    "records"
                };
                v[list].as_array_mut().unwrap().push(x.clone());
            }
            let (mut bill, mut claim) = (Value::Null, Value::Null);
            for (list, id, out) in [
                ("documents", "d_billaaaaaaaaaaaaaaaa", &mut bill),
                ("records", "r_billedaaaaaaaaaaaaaa", &mut claim),
            ] {
                let list = v[list].as_array_mut().unwrap();
                let at = list.iter().position(|x| x["id"] == id).unwrap();
                *out = list.remove(at);
            }
            change(&mut bill, &mut claim);
            v["documents"].as_array_mut().unwrap().push(bill);
            v["records"].as_array_mut().unwrap().push(claim);
            std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            let answers = every_answer(&t, None);
            if held {
                for (name, v) in &answers {
                    assert!(!v.to_string().contains(later), "{name}: {v}");
                    assert!(!v.to_string().contains("SAMPLETON"), "{name}: {v}");
                }
            } else {
                assert!(answers.values().any(|v| v.to_string().contains(later)));
            }
            views_of(&e, &alex).0["private"]["records"][later].clone()
        };
    let after = |change: &dyn Fn(&mut Value, &mut Value)| after_with(change, &[], true);
    let why = |given: bool| {
        let mut why = json!({"area": "mental_health", "from": "clinician", "learned": "linked"});
        if given {
            why["given"] = true.into();
        }
        why
    };
    assert_eq!(after(&|_, _| {}), why(false));
    // Either is entered in error.
    let error = |x: &mut Value| {
        let of = x["provenance"]["raw_path"].as_str();
        let of = of.or(x["provenance"][0]["raw_path"].as_str()).unwrap();
        x["words"] = json!([{"raw_path": of, "status": "entered-in-error"}]);
    };
    assert_eq!(after(&|bill, _| error(bill)), why(false));
    assert_eq!(after(&|_, claim| error(claim)), why(false));
    // Either is given otherwise, or both.
    let counseling = json!([{"organization": "Example Counseling"}]);
    let sampleton = json!([{"fields": {"provider": "E SAMPLETON"}}]);
    let bill_is = |bill: &mut Value| {
        bill["organization"] = "Example Health Group".into();
        bill["given"] = counseling.clone();
    };
    let claim_is = |claim: &mut Value| {
        claim["display"] = "Sample visit \u{b7} Example Walk-in".into();
        claim["fields"]["provider"] = "Example Walk-in".into();
        claim["given"] = sampleton.clone();
    };
    assert_eq!(after(&|bill, _| bill_is(bill)), why(true));
    assert_eq!(after(&|_, claim| claim_is(claim)), why(true));
    // A clinician only a source gave is opened by no name the list shows.
    let billed = "r_billedaaaaaaaaaaaaaa";
    e.ok(&["private", "unmark", billed, "--clinician"]);
    let marks = std::fs::read_to_string(dir.join("marks.json")).unwrap();
    let marks: Value = serde_json::from_str(&marks).unwrap();
    let mark = &marks["clinicians"][0];
    assert!(mark.get("printed").is_none(), "{mark}");
    assert_eq!(mark["given"], true, "{mark}");
    let list = e.ok(&["private", "list"]);
    let row = &list["clinicians_opened"][0];
    assert_eq!(
        (&row["clinician"], &row["given"]),
        (&Value::Null, &json!(true))
    );
    assert!(!list["clinicians_opened"].to_string().contains("SAMPLETON"));
    let text = || {
        let out = e.run(&["private", "list"]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let listed = text();
    assert!(!listed.contains("E SAMPLETON"), "{listed}");
    assert!(listed.contains("CLINICIAN"), "{listed}");
    let line = listed.lines().find(|l| l.contains("o_")).unwrap();
    assert!(line.contains("yes"), "{line}");
    e.ok(&["private", "reset", billed, "--clinician"]);
    let marks = std::fs::read_to_string(dir.join("marks.json")).unwrap();
    assert!(!marks.contains("SAMPLETON"), "{marks}");
    // With no clinician marks, the list has no table of them.
    assert!(!text().contains("CLINICIAN"));
    let both = |bill: &mut Value, claim: &mut Value| {
        bill_is(bill);
        claim_is(claim);
    };
    assert_eq!(after(&both), why(true));
    // A source names both by one organization, so that its event joins them by
    // it: the day holds as it did.
    let one_organization = |bill: &mut Value, claim: &mut Value| {
        claim_is(claim);
        bill["organization"] = "Example Walk-in".into();
        bill["given"] = counseling.clone();
    };
    assert_eq!(after(&one_organization), why(true));
    // The bill now names the claim's practice, as a source has both now.
    let walk_in = |bill: &mut Value, claim: &mut Value| {
        both(bill, claim);
        bill["organization"] = "Example Walk-in".into();
    };
    assert_eq!(after(&walk_in), why(true));
    // Another clinician's visit of the same day: the bill's day holds both of
    // that day, and links neither.
    let v: Value = serde_json::from_slice(&was).unwrap();
    let of = |list: &str, id: &str| {
        let all = v[list].as_array().unwrap();
        all.iter().find(|x| x["id"] == id).unwrap().clone()
    };
    let claim = |id: &str, day: &str, who: &str| {
        let mut c = of("records", "r_billedaaaaaaaaaaaaaa");
        c["id"] = id.into();
        c["key"] = format!("claim|{id}|{day}").into();
        c["date"] = day.into();
        c["fields"]["billable_period"] = json!({"start": day, "end": day});
        c["fields"]["provider"] = who.into();
        c["display"] = format!("Sample visit \u{b7} {who}").into();
        c
    };
    let second = claim("r_secondaaaaaaaaaaaaaa", "2024-10-01", "J SAMPLE");
    assert_eq!(
        after_with(&|_, _| {}, std::slice::from_ref(&second), false),
        Value::Null
    );
    let (files, _) = views_of(&e, &alex);
    let day = json!({"area": "mental_health", "from": "clinician", "learned": "day"});
    assert_eq!(files["private"]["records"]["r_billedaaaaaaaaaaaaaa"], day);
    assert_eq!(files["private"]["records"]["r_secondaaaaaaaaaaaaaa"], day);
    // A second day of the practice's that the clinician has links them.
    let mut receipt = of("documents", "d_billaaaaaaaaaaaaaaaa");
    receipt["id"] = "d_receiptaaaaaaaaaaaaa".into();
    receipt["date"] = "2024-11-12".into();
    let more = [
        second,
        claim("r_thirdaaaaaaaaaaaaaaa", "2024-11-12", "E SAMPLETON"),
        claim("r_fourthaaaaaaaaaaaaaa", "2024-11-12", "J PLACEHOLDER"),
        receipt,
    ];
    assert_eq!(after_with(&|_, _| {}, &more, true), why(false));
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A visit is private by its name and its reason, a condition with no ICD-10
/// code by its name, a medicine and its fill by a brand, a report by its
/// conclusion, a result by a value that is a text, and a condition by the codes
/// that say an area, in every answer and view.
#[test]
fn what_a_record_says_in_its_own_words_is_private_everywhere() {
    const HELD: [(&str, &str, &str); 9] = [
        ("r_reasonedaaaaaaaaaaaa", "mental_health", "words"),
        ("r_namedvisitaaaaaaaaaa", "mental_health", "words"),
        ("r_uncodedaaaaaaaaaaaaa", "mental_health", "words"),
        ("r_othercodeaaaaaaaaaaa", "substance_use", "words"),
        ("r_familyaaaaaaaaaaaaaa", "substance_use", "code"),
        ("r_brandaaaaaaaaaaaaaaa", "mental_health", "medicine"),
        ("r_brandfillaaaaaaaaaaa", "mental_health", "medicine"),
        ("r_toldaaaaaaaaaaaaaaaa", "sexual_health", "test"),
        ("r_textvalueaaaaaaaaaaa", "sexual_health", "test"),
    ];
    const OPEN: [&str; 6] = [
        "r_earvisitaaaaaaaaaaaa",
        "r_heartaaaaaaaaaaaaaaa",
        "r_noseaaaaaaaaaaaaaaaa",
        "r_nosefillaaaaaaaaaaaa",
        "r_eartoldaaaaaaaaaaaaa",
        "r_earvalueaaaaaaaaaaaa",
    ];
    const WORDS: [&str; 9] = [
        "Anxiety",
        "anxiety",
        "Behavioral",
        "Tobacco",
        "Sample habit",
        "Zoloft",
        "Lexapro",
        "HIV",
        "Chlamydia",
    ];
    let e = Env::new("words");
    let dir = fixture_household(&e, "words", &["index.json"]);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    let t = e.tools();
    let answers = |person: Option<&str>| -> Vec<Value> {
        let mut all: Vec<Value> = every_answer(&t, person).into_values().collect();
        for form in ["concise", "detailed"] {
            let mut args = json!({"kind": "medications", "response_format": form});
            if let Some(p) = person {
                args["person"] = p.into();
            }
            let r = call(&t, RECORDS, args);
            all.push(assert_fits(&t, RECORDS, &r).clone());
        }
        // Words that name no title here: what is named is shown.
        for word in ["follow", "seen", "loratadine", "ear"] {
            let mut args = json!({"query": word});
            if let Some(p) = person {
                args["person"] = p.into();
            }
            let r = call(&t, SEARCH, args);
            let v = assert_fits(&t, SEARCH, &r).clone();
            all.push(v["items"].clone());
        }
        all
    };
    let (files, _) = views_of(&e, &alex);
    let (shared, own) = (answers(None), answers(Some("Alex")));
    for (id, area, from) in HELD {
        let why = &files["private"]["records"][id];
        assert_eq!(*why, json!({"area": area, "from": from}), "{id}");
        for v in &shared {
            assert!(!v.to_string().contains(id), "{id}: {v}");
        }
        assert!(own.iter().any(|v| v.to_string().contains(id)), "{id}");
    }
    for word in WORDS {
        for v in &shared {
            assert!(!v.to_string().contains(word), "{word}: {v}");
        }
    }
    for id in OPEN {
        assert!(files["private"]["records"].get(id).is_none(), "{id}");
        assert!(shared.iter().any(|v| v.to_string().contains(id)), "{id}");
    }
    // Of the views an app shows the household, what search finds is marked.
    let own = row_of(
        &every_answer(&t, Some("Alex"))["timeline, detailed"],
        HELD[0].0,
    );
    assert_eq!(own["private"], "mental_health");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// The words, number and name of a private line, diagnosis or payer note of an
/// open item are in no answer that names no person: not in its title, its
/// event, a search, or what an answer counts. Its amounts are, and what is left
/// out is counted.
#[test]
fn a_private_part_of_an_open_item_is_in_no_answer_about_the_household() {
    let (e, alex) = parts_household("parts");
    let t = e.tools();
    let mut shared = every_answer(&t, None);
    let mut own = every_answer(&t, Some("Alex"));
    for q in ["feelings", "96127", "depression", "group hour", "tobacco"] {
        for (answers, person) in [(&mut shared, None), (&mut own, Some("Alex"))] {
            let mut args = json!({"query": q, "limit": 50});
            if let Some(p) = person {
                args["person"] = p.into();
            }
            let v = assert_fits(&t, SEARCH, &call(&t, SEARCH, args)).clone();
            answers.insert(format!("search, {q}"), v);
        }
    }
    for word in PRIVATE_WORDS {
        for (name, v) in &shared {
            // A search that names what is all private finds it, marked.
            let all = [v.clone()];
            let items = v["items"].as_array().map_or(&all[..], Vec::as_slice);
            let open = items.iter().filter(|i| i.get("private").is_none());
            for i in open {
                assert!(!i.to_string().contains(word), "{name}: {word}: {i}");
            }
        }
        let mut theirs = own.values();
        assert!(theirs.any(|v| v.to_string().contains(word)), "{word}");
    }
    let (files, _) = views_of(&e, &alex);
    for (id, says) in PARTS {
        assert_eq!(files["private"]["parts"][id]["says"], says, "{id}");
        let list = match &id[..2] {
            "r_" => "claims, detailed",
            _ => "documents, detailed",
        };
        let (open, whole) = (row_of(&shared[list], id), row_of(&own[list], id));
        assert_eq!(open["id"], id, "{list}");
        assert!(open.get("private").is_none(), "{open}");
        assert!(whole.get("not_shown").is_none(), "{whole}");
        if list.starts_with("claims") {
            assert_eq!(open["not_shown"], says, "{id}");
            for k in ["amounts", "provider", "insurer", "type"] {
                assert_eq!(open["fields"][k], whole["fields"][k], "{id}: {k}");
            }
            assert_eq!(open["you_owe"], whole["you_owe"], "{id}");
            assert_eq!(open["detail"], whole["detail"], "{id}");
        }
    }
    // What is said of a claim by the lines that are left.
    let mixed = row_of(&shared["claims, detailed"], PARTS[0].0);
    let name = "Sample visit and Ear wax look · Example Pediatrics";
    assert_eq!(mixed["title"], name);
    assert_eq!(mixed["fields"]["items"].as_array().unwrap().len(), 2);
    let checks = row_of(&shared["claims, detailed"], PARTS[1].0);
    assert_eq!(checks["title"], "Ear wax look · Example Pediatrics");
    let second = row_of(&shared["claims, detailed"], PARTS[5].0);
    let diagnoses = second["fields"]["diagnoses"].as_array().unwrap();
    assert_eq!(diagnoses.len(), 1, "{diagnoses:?}");
    assert_eq!(second["fields"]["payer_notes"], json!(["Paid in full"]));
    // By number, a private line with a name that says nothing is gone too.
    for id in [PARTS[2].0, PARTS[3].0, PARTS[6].0] {
        let row = row_of(&shared["claims, detailed"], id);
        assert_eq!(row["fields"]["items"].as_array().unwrap().len(), 1, "{id}");
    }
    // The same in its event, in the timeline, and in a search for what is left.
    let holding = |answers: &BTreeMap<String, Value>, id: &str| -> Value {
        let mut events = answers["events, detailed"]["items"]
            .as_array()
            .unwrap()
            .iter();
        let of = events.find(|e| e["fields"]["members"].to_string().contains(id));
        of.unwrap().clone()
    };
    for (id, says) in &PARTS[..5] {
        let event = holding(&shared, id);
        assert_eq!(event["not_shown"], *says, "{event}");
        assert!(event.get("private").is_none(), "{event}");
        let was = holding(&own, id);
        assert!(was.get("not_shown").is_none(), "{was}");
        assert_eq!(event["fields"]["money"], was["fields"]["money"], "{id}");
        let members = event["fields"]["members"].as_array().unwrap();
        let mut of = members.iter().filter(|m| m["record"] == **id);
        let title = row_of(&shared["claims, detailed"], id)["title"].clone();
        assert_eq!(of.next().unwrap()["title"], title);
        let row = row_of(&shared["timeline, concise"], id);
        assert_eq!((&row["title"], &row["not_shown"]), (&title, &json!(says)));
    }
    // An event is of the kind that what is left makes it.
    for (answers, title) in [(&shared, "Office visit"), (&own, "Tests")] {
        assert_eq!(holding(answers, LABS[0])["title"], title);
    }
    let checks = holding(&shared, PARTS[1].0);
    assert!(checks["detail"]
        .as_str()
        .unwrap()
        .starts_with("Ear wax look;"));
    for (query, hit) in [("wax", true), ("feelings", false)] {
        let args = json!({"query": query, "limit": 50});
        let v = assert_fits(&t, SEARCH, &call(&t, SEARCH, args)).clone();
        let row = row_of(&v, PARTS[0].0);
        assert_eq!(row["id"] == PARTS[0].0, hit, "{query}: {v}");
        if hit {
            assert_eq!(
                (&row["title"], &row["not_shown"]),
                (&json!(name), &json!(PARTS[0].1))
            );
        } else {
            let warnings = v["warnings"].to_string();
            assert!(warnings.contains("private-per-person"), "{warnings}");
        }
    }
    // An open event takes no place from a private paper.
    let doctor = "r_doctoraaaaaaaaaaaaaa";
    assert_eq!(holding(&own, doctor)["source"], "Sample Riverside Group");
    assert!(holding(&shared, doctor).get("source").is_none());
    // One asked for by its id is the same as in the list.
    let id = holding(&own, PARTS[0].0)["id"].clone();
    let r = call(&t, RECORDS, json!({"kind": "events", "id": id}));
    let v = assert_fits(&t, RECORDS, &r);
    assert_eq!(v["items"][0]["not_shown"], PARTS[0].1, "{v}");
    assert!(!v.to_string().contains("feelings"), "{v}");
    // Only the household opens one.
    e.ok(&["private", "unmark", PARTS[0].0]);
    let v = &every_answer(&t, None)["claims, detailed"];
    let mixed = row_of(v, PARTS[0].0);
    assert!(mixed["title"].as_str().unwrap().contains("Quick feelings"));
    assert!(mixed.get("not_shown").is_none(), "{mixed}");
    // The household's word on an event opens the event, and not its claim.
    let every = "r_everyaaaaaaaaaaaaaaa";
    let event = holding(&own, every);
    let (id, was) = (event["id"].clone(), event["title"].clone());
    assert_eq!(event["private"], "mental_health");
    e.ok(&["private", "unmark", id.as_str().unwrap()]);
    let v = &every_answer(&t, None)["events, detailed"];
    let event = row_of(v, id.as_str().unwrap());
    assert_eq!(event["id"], id, "{v}");
    assert_eq!(event["title"], was, "{event}");
    assert!(event["fields"].get("private_members").is_none(), "{event}");
    assert_eq!(event["detail"], "still expected: a bill");
    for k in ["source", "you_owe", "not_shown"] {
        assert!(event.get(k).is_none(), "{k}: {event}");
    }
    for k in ["what", "place", "clinicians", "money"] {
        assert!(event["fields"].get(k).is_none(), "{k}: {event}");
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Of a bill's, a receipt's or an explanation's text, the lines that say an
/// area are read only where the person is named.
#[test]
fn a_papers_private_lines_are_read_only_where_its_person_is_named() {
    let (e, alex) = parts_household("lines");
    let t = e.tools();
    let read = |args: Value| assert_fits(&t, DOCUMENT, &call(&t, DOCUMENT, args)).clone();
    for (id, text, words) in [
        (
            ACCOUNT,
            "Example Pediatrics\nSample visit 20.00\n(lines not shown)\n\
             Ear wax look 20.00\nTotal 60.00--- page 2 ---Questions? Call us.\n\
             (lines not shown)\nThank you",
            ["Depression screening", "PHQ-9", "Fagerstrom"],
        ),
        (
            EXPLAINED,
            "Example Health Plan\n99213 Sample visit\n(lines not shown)\n\
             This is not a bill",
            ["96127", "Behavioral", "health hour"],
        ),
        (
            AFTERWARD,
            "Sample visit\n(lines not shown)\n",
            ["Depression", "screening", "done"],
        ),
    ] {
        let v = read(json!({"id": id}));
        assert_eq!(v["text"], text);
        let of = PARTS.iter().find(|(p, _)| *p == id).unwrap().1;
        let hint = format!("{of}: pass Alex Testperson as person for all of it.");
        assert_eq!(v["hint"], hint);
        let whole = read(json!({"id": id, "person": "Alex"}));
        assert!(whole.get("hint").is_none(), "{whole}");
        for word in words {
            assert!(!v.to_string().contains(word), "{word}");
            assert!(whole.to_string().contains(word), "{word}");
        }
        assert_eq!(whole["text_chars"], files_text(&e, id).chars().count());
    }
    // One with none.
    let id = "d_paidslipaaaaaaaaaaaa";
    let v = read(json!({"id": id}));
    assert!(v.get("hint").is_none(), "{v}");
    assert_eq!(v["text"], files_text(&e, id));
    let r = call(&t, DOCUMENT, json!({"id": ACCOUNT, "person": "Sam"}));
    assert!(r.is_error(), "{}", r.text());
    // A private record that tells of an open paper is named with its person.
    let letter = "d_letteraaaaaaaaaaaaaa";
    e.ok(&["private", "unmark", letter]);
    let v = read(json!({"id": letter}));
    assert!(v.get("records").is_none(), "{v}");
    let v = read(json!({"id": letter, "person": "Alex"}));
    let name = "Depression screening · Example Pediatrics";
    assert_eq!(v["records"], json!([name]), "{v}");
    // It is cut where it says, in the text the view has.
    let (files, _) = views_of(&e, &alex);
    for id in [ACCOUNT, EXPLAINED] {
        let text = files_text(&e, id);
        let places = files["private"]["parts"][id]["text"].as_array().unwrap();
        let cut = places.iter().map(|p| {
            let at = p[0].as_u64().unwrap() as usize;
            &text[at..at + p[1].as_u64().unwrap() as usize]
        });
        assert_eq!(cut.count(), 3, "{id}");
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A text of the parts fixture.
fn files_text(e: &Env, id: &str) -> String {
    let path = e.records().join("Alex Testperson/text.json");
    let v: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    v["texts"][id].as_str().unwrap().to_string()
}

/// What `private.json` says of the parts, whole: the fixture `parts.json` has an
/// item's by its id, and an event's by that of a member.
#[test]
fn the_private_view_says_what_is_left_out_of_each_open_item() {
    let (e, alex) = parts_household("parts-view");
    let (files, _) = views_of(&e, &alex);
    let events = files["events"]["events"].as_array().unwrap();
    let mut told = files["private"]["parts"].as_object().unwrap().clone();
    let of_events: Vec<String> = told
        .keys()
        .filter(|k| k.starts_with("e_"))
        .cloned()
        .collect();
    for id in of_events {
        let part = told.remove(&id).unwrap();
        let event = events.iter().find(|x| x["id"] == id.as_str()).unwrap();
        let member = event["members"][0]["record"].as_str().unwrap();
        told.insert(format!("event of {member}"), part);
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/parts/parts.json");
    let want: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for (id, part) in want.as_object().unwrap() {
        assert_eq!(told.remove(id).as_ref(), Some(part), "{id}");
    }
    assert!(told.is_empty(), "{told:?}");
    assert!(files["private"].get("clear_events").is_none());
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A person's views by the name a reader asks for them by.
fn view_bytes(e: &Env, pid: &str) -> BTreeMap<String, Vec<u8>> {
    e.ok(&["views", "write"]);
    let mut out = BTreeMap::new();
    for f in std::fs::read_dir(e.records().join("views").join(pid)).unwrap() {
        let path = f.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        let mut parts: Vec<&str> = name.split('.').collect();
        if parts.len() == 3 {
            parts.remove(1);
        }
        out.insert(parts.join("."), std::fs::read(&path).unwrap());
    }
    out
}

/// A search of one person's views, as docs/data-contract.md tells a reader to:
/// the hits, best first, as `(id, title, snippet)`, without their private parts.
fn search_of_views(
    files: &BTreeMap<String, Vec<u8>>,
    terms: &[&str],
) -> Vec<(String, String, String)> {
    let json = |name: &str| -> Value {
        files
            .get(name)
            .map_or(Value::Null, |b| serde_json::from_slice(b).unwrap())
    };
    let (parts, private) = (json("search-parts.json"), json("private.json"));
    let bin = &files["search-items.bin"];
    let u32_at =
        |i: usize| u32::from_le_bytes(bin[4 * i..4 * (i + 1)].try_into().unwrap()) as usize;
    let n = u32_at(0);
    let texts: Vec<usize> = (0..=n).map(|i| u32_at(1 + i)).collect();
    let metas: Vec<usize> = (0..=n).map(|i| u32_at(2 + n + i)).collect();
    let rest = &bin[4 * (1 + 2 * (n + 1))..];
    let packs: Vec<u8> = (0..n.div_ceil(512))
        .flat_map(|k| files[&format!("search-hay-{k}.bin")].clone())
        .collect();
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let labs = terms == ["labs"];
    let mut found = Vec::new();
    for i in 0..n {
        let item: Value = serde_json::from_slice(&rest[metas[i]..metas[i + 1]]).unwrap();
        let id = item[2].as_str().unwrap();
        let held = ["records", "documents", "studies"];
        if held.iter().any(|k| private[*k].get(id).is_some()) {
            continue;
        }
        let part = &parts[i.to_string()];
        let cuts: Vec<[usize; 2]> =
            serde_json::from_value(part["cuts"].clone()).unwrap_or_default();
        let display = private["parts"][id]["display"].as_str();
        let title = display.or(item[3].as_str()).unwrap().to_string();
        let head = match cuts.first() {
            Some([0, _]) => format!("{title}\n"),
            _ => String::new(),
        };
        let mut left = head.clone();
        let hay = &packs[texts[i]..texts[i + 1]];
        let mut at = 0;
        for [start, len] in &cuts {
            left.push_str(std::str::from_utf8(&hay[at..*start]).unwrap());
            at = start + len;
        }
        left.push_str(std::str::from_utf8(&hay[at..]).unwrap());
        // Each word's occurrences, and where the first is in what is left.
        let mut score = 0;
        let mut first = usize::MAX;
        let mut all = true;
        for t in terms {
            let start: String = t.chars().take(2).collect();
            let name = match t.chars().count() {
                1 => format!("search-1-{}.json", hex(t)),
                _ => format!("search-{}.json", hex(&start)),
            };
            let shard = json(&name);
            let mut words: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for (w, posts) in shard.as_object().into_iter().flatten() {
                let posts: Vec<usize> = serde_json::from_value(posts.clone()).unwrap();
                for p in posts.chunks(3).filter(|p| p[0] == i) {
                    let cut = cuts.iter().filter(|[s, _]| *s <= p[2]);
                    let before: usize = cut.map(|[_, len]| len).sum();
                    words.insert(w.clone(), (p[1], head.len() + p[2] - before.min(p[2])));
                }
            }
            for (w, of) in part["words"].as_object().into_iter().flatten() {
                let of: Vec<usize> = serde_json::from_value(of.clone()).unwrap();
                match of[..] {
                    [count, at] => drop(words.insert(w.clone(), (count, at))),
                    _ => drop(words.remove(w)),
                }
            }
            let mut of = words.iter().filter(|(w, _)| w.starts_with(t)).peekable();
            all &= of.peek().is_some();
            for (_, (count, at)) in of {
                score += count;
                first = first.min(*at);
            }
        }
        let lab = labs && part.get("lab").is_none();
        let lab = lab.then(|| {
            (0..)
                .map_while(|k| files.get(&format!("search-labs-{k}.json")))
                .flat_map(|b| serde_json::from_slice::<Vec<Value>>(b).unwrap())
                .find(|row| row[0] == i)
                .map(|row| row[5].as_str().unwrap_or_default().to_string())
        });
        let snippet = match (all, lab.flatten()) {
            (true, _) => {
                let floor = |mut x: usize| {
                    x = x.min(left.len());
                    while !left.is_char_boundary(x) {
                        x -= 1;
                    }
                    x
                };
                let (from, to) = (floor(first.saturating_sub(60)), floor(first + 100));
                let words: Vec<&str> = left[from..to].split_whitespace().collect();
                format!(
                    "{}{}{}",
                    if from > 0 { "…" } else { "" },
                    words.join(" "),
                    if to < left.len() { "…" } else { "" }
                )
            }
            (false, Some(detail)) => {
                score = 0;
                detail
            }
            (false, None) => continue,
        };
        found.push((score, i, id.to_string(), title, snippet));
    }
    found.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
    found
        .into_iter()
        .map(|(_, _, id, title, snippet)| (id, title, snippet))
        .collect()
}

/// A reader of the views finds what the tool does of open items, by the same
/// words, with the same titles and snippets, in the same order.
#[test]
fn a_search_of_the_views_leaves_out_the_same_parts() {
    let (e, alex) = parts_household("parts-search");
    let t = e.tools();
    let files = view_bytes(&e, &alex);
    let parts: Value = serde_json::from_slice(&files["search-parts.json"]).unwrap();
    let shapes = parts.as_object().unwrap();
    assert!(shapes.values().any(|p| p["lab"] == false), "{parts}");
    let mut hits = 0;
    for query in [
        "wax",
        "sample visit",
        "form",
        "usd",
        "feelings",
        "96127",
        "medicine",
        "facility",
        "example",
        "9",
        "paid",
        "screening",
        "health",
        "and",
        "more",
        "1 more",
        "0900",
        "group hour",
        "40",
        "visit example",
        "a",
        "depression",
        "labs",
        "account thank",
        "behavioral",
        "drug screen",
        "blood count",
        "not a bill",
    ] {
        let v = call(&t, SEARCH, json!({"query": query, "limit": 100}));
        let v = assert_fits(&t, SEARCH, &v);
        let of = |k: &str, i: &Value| i[k].as_str().unwrap().to_string();
        let items = v["items"].as_array().unwrap().iter();
        let told: Vec<(String, String, String)> = items
            .filter(|i| i["person"] == "Alex Testperson" && i["kind"] != "note")
            .filter(|i| i.get("private").is_none())
            .map(|i| (of("id", i), of("title", i), of("snippet", i)))
            .collect();
        let terms: Vec<&str> = query.split(' ').collect();
        assert_eq!(search_of_views(&files, &terms), told, "{query}");
        hits += told.len();
    }
    assert!(hits > 100, "{hits}");
    // Nothing with a part, nothing left out.
    e.ok(&["private", "unmark", PARTS[0].0]);
    let fewer: Value = serde_json::from_slice(&view_bytes(&e, &alex)["search-parts.json"]).unwrap();
    assert_eq!(fewer.as_object().unwrap().len(), shapes.len() - 1);
    for (id, _) in &PARTS[1..] {
        e.ok(&["private", "unmark", id]);
    }
    for id in LABS {
        e.ok(&["private", "unmark", id]);
    }
    let parts = |pid: &str| view_bytes(&e, pid).remove("search-parts.json").unwrap();
    assert_eq!(parts(&alex), b"{}");
    // So says the view of a person with none, and so do their private items'
    // `parts`: none, and not that nothing judged them.
    let robin = h_id(&e, "Robin Testperson");
    assert_eq!(parts(&robin), b"{}");
    let (files, _) = views_of(&e, &robin);
    assert_eq!(files["private"]["parts"], json!({}));
    // Views of this version that lack it are made again.
    let views = e.records().join("views");
    let mut all: Value =
        serde_json::from_slice(&std::fs::read(views.join("views.json")).unwrap()).unwrap();
    let files = all["people"][&alex]["files"].as_object_mut().unwrap();
    let md5 = files.remove("search-parts.json").unwrap();
    let stored = format!("search-parts.{}.json", &md5.as_str().unwrap()[..12]);
    std::fs::remove_file(views.join(&alex).join(stored)).unwrap();
    std::fs::write(views.join("views.json"), serde_json::to_vec(&all).unwrap()).unwrap();
    assert_eq!(parts(&alex), b"{}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// At the Mac, the list of what is private says which open items have a part.
#[test]
fn the_private_list_says_which_open_items_have_a_private_part() {
    let (e, _) = parts_household("parts-list");
    let v = e.ok(&["private", "list", "--person", "Alex", "--limit", "50"]);
    let parts = v["parts"].as_array().unwrap();
    for (id, says) in PARTS {
        let row = parts.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row["not_shown"], says, "{row}");
        let kind = if id.starts_with("r_") {
            "record"
        } else {
            "document"
        };
        assert_eq!(row["kind"], kind, "{row}");
    }
    assert!(parts.iter().any(|r| r["kind"] == "event"), "{parts:?}");
    let items = v["items"].as_array().unwrap();
    for (id, _) in PARTS {
        assert!(items.iter().all(|r| r["id"] != id), "{id}");
    }
    e.ok(&["private", "unmark", PARTS[0].0]);
    let v = e.ok(&["private", "list", "--person", "Alex", "--limit", "50"]);
    let parts = v["parts"].as_array().unwrap();
    assert!(parts.iter().all(|r| r["id"] != PARTS[0].0), "{parts:?}");
    // The limit is of each of the two lists, newest first.
    let few = e.ok(&["private", "list", "--person", "Alex", "--limit", "2"]);
    for k in ["items", "parts"] {
        let (few, all) = (few[k].as_array().unwrap(), v[k].as_array().unwrap());
        assert_eq!(few[..], all[..2], "{k}");
    }
    let none = e.ok(&["private", "list", "--person", "Robin"]);
    assert_eq!(none["parts"], json!([]), "{none}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// In the chart of a child under 11 on the day, what a grown person answers is
/// about somebody else: nothing has it but a count of it, and it opens by its
/// id at the Mac.
#[test]
fn what_is_about_another_person_is_in_no_answer_or_view() {
    let e = Env::new("another");
    let dir = fixture_household(&e, "questionnaires", &["index.json"]);
    let alex = h_id(&e, "Alex Testperson");
    let path = e.records().join("household.json");
    let born = |day: &str| {
        let mut h: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let people = h["people"].as_array_mut().unwrap().iter_mut();
        for p in people.filter(|p| p["id"] == alex.as_str()) {
            p["birth_date"] = day.into();
        }
        std::fs::write(&path, h.to_string()).unwrap();
    };
    born("2015-02-03");
    let t = e.tools();
    let mut answers = every_answer(&t, Some("Alex"));
    for (name, v) in every_answer(&t, None) {
        answers.insert(format!("{name}, of everyone"), v);
    }
    let (files, entry) = views_of(&e, &alex);
    let line = format!("{} items about another person, not shown", GROWN.len());
    for (name, v) in answers.iter().chain(&files) {
        let text = v.to_string();
        for id in GROWN {
            assert!(!text.contains(id), "{name}: {id}");
        }
        for word in NAMED {
            assert!(!text.contains(word), "{name}: {word}");
        }
        // What lists results, papers or everything of the person counts it.
        let counts = ["results, ", "tests, ", "timeline, ", "documents, "]
            .iter()
            .any(|k| name.starts_with(k) && !name.ends_with("everyone"));
        assert_eq!(text.contains(&line), counts, "{name}: {text}");
        assert!(counts || !text.contains("about another"), "{name}: {text}");
    }
    let mut ids: Vec<&str> = GROWN.to_vec();
    ids.sort_unstable();
    assert_eq!(entry["about_another"], json!(ids));
    // The person's own, private, and what is neither, are there.
    let listed = answers["results, detailed"].to_string();
    for id in ANY_AGE.iter().chain([&SUNLIGHT]) {
        assert!(listed.contains(id), "{id}");
    }
    assert!(answers["documents, detailed"].to_string().contains(LEAFLET));
    for id in ANY_AGE {
        let area = if USE.contains(&id) {
            "substance_use"
        } else {
            "mental_health"
        };
        assert_eq!(files["private"]["records"][id]["area"], area, "{id}");
    }

    // The commands: lists count it, for one person alone.
    for list in [vec!["results"], vec!["timeline"], vec!["documents", "list"]] {
        for person in [None, Some("Alex")] {
            let mut args = list.clone();
            args.extend(person.iter().flat_map(|p| ["--person", p]));
            let text = e.ok(&args).to_string();
            for x in GROWN.iter().chain(&NAMED) {
                assert!(!text.contains(x), "{args:?}: {x}");
            }
            assert_eq!(text.contains(&line), person.is_some(), "{args:?}: {text}");
        }
    }
    for args in [
        vec!["search", "depression"],
        vec!["search", "score", "--person", "Alex"],
        vec!["events", "list"],
        vec!["private", "list"],
        vec!["people", "show", "Alex"],
    ] {
        let text = e.ok(&args).to_string();
        for x in GROWN.iter().chain(&NAMED) {
            assert!(!text.contains(x), "{args:?}: {x}");
        }
    }
    // A request's, or any other, that names it finds nothing.
    for id in [GROWN[0], "d_sheetaaaaaaaaaaaaaaa"] {
        assert!(
            !e.run(&["--json", "private", "mark", id]).status.success(),
            "{id}"
        );
    }
    assert!(call(&t, DOCUMENT, json!({"id": "d_sheetaaaaaaaaaaaaaaa"})).is_error());

    // At the Mac, by its id.
    let listed = e.ok(&["records", "about-another", "--person", "Alex"]);
    let rows = listed["items"].as_array().unwrap();
    let mut got: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    got.sort_unstable();
    assert_eq!(got, ids);
    let one = e.ok(&["records", "show", GROWN[0]]);
    assert_eq!(one["display"], "Patient health questionnaire, total");
    assert_eq!(
        one["notes"],
        json!(["about another person, in Alex Testperson's chart"])
    );
    let own = e.ok(&["records", "show", SUNLIGHT]);
    assert!(own.get("notes").is_none(), "{own}");

    // Under 11 on that day, and not on the birthday itself.
    let held = |day: &str| {
        born(day);
        let (_, entry) = views_of(&e, &alex);
        let ids = entry["about_another"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        ids.contains(&json!(GROWN[0]))
    };
    assert!(held("2013-03-05"));
    assert!(!held("2013-03-04"));
    // What its source says is of another is, at any age.
    born("1984-05-06");
    let index = dir.join("index.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
    let records = v["records"].as_array_mut().unwrap().iter_mut();
    for r in records.filter(|r| r["id"] == SUNLIGHT) {
        r["fields"]["about"] = "a parent".into();
    }
    std::fs::write(&index, v.to_string()).unwrap();
    let (files, entry) = views_of(&e, &alex);
    assert_eq!(entry["about_another"], json!([SUNLIGHT]));
    assert!(files.values().all(|v| !v.to_string().contains(SUNLIGHT)));
    assert_eq!(
        e.ok(&["records", "show", SUNLIGHT])["notes"],
        json!(["about a parent, in Alex Testperson's chart"])
    );
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A parent, Alex, and their child, Robin, with the events of one linked to the
/// other's.
fn linked_household(e: &Env) {
    household(e);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events");
    let read = |p: &Path| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    let path = e.records().join("household.json");
    let mut h = read(&path);
    h["people"] = read(&fixtures.join("household.json"))["people"].clone();
    h["sources"] = json!([]);
    std::fs::write(&path, h.to_string()).unwrap();
    for (name, folder) in [("parent", "Alex Example"), ("child", "Robin Example")] {
        let dir = e.records().join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["index", "text"] {
            let from = fixtures.join(format!("{name}.{f}.json"));
            std::fs::copy(from, dir.join(format!("{f}.json"))).unwrap();
        }
    }
}

fn events_in(t: &MedrecTools, person: Option<&str>) -> Vec<Value> {
    let mut args = json!({"kind": "events", "response_format": "detailed", "limit": 50});
    if let Some(p) = person {
        args["person"] = p.into();
    }
    let r = call(t, RECORDS, args);
    assert_fits(t, RECORDS, &r)["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// The place of a linked person's event (X1) is as private as that is: in no
/// answer, about its own person too, where it is private, holds something
/// private, is not there, or what is private of theirs is not known.
#[test]
fn a_place_of_another_persons_event_is_as_private_as_that_is() {
    let e = Env::new("linked-place");
    linked_household(&e);
    let t = e.tools();
    let (hospital, intake) = ("Example Harbor Hospital", "r_intakeoneaaaaaaaaaaa");
    // Whether it says the place, in each answer.
    let says = |t: &MedrecTools| {
        [None, Some("Robin")].map(|person| {
            let events = events_in(t, person);
            let holds = |x: &&Value| x["fields"]["members"].to_string().contains(intake);
            let event = events.iter().find(holds).unwrap().clone();
            assert_ne!(event["private"], "household", "{event}");
            let mut args = json!({"kind": "events", "name": "harbor", "limit": 50});
            if let Some(p) = person {
                args["person"] = p.into();
            }
            let named = call(t, RECORDS, args);
            let id = event["id"].as_str().unwrap();
            let found = assert_fits(t, RECORDS, &named).to_string().contains(id);
            assert_eq!(found, event["source"] == hospital, "{event}");
            assert_eq!(found, event.to_string().contains(hospital), "{event}");
            found
        })
    };
    assert_eq!(says(&t), [true, true]);
    let stay = {
        let events = events_in(&t, Some("Alex"));
        let holds = |x: &&Value| x["fields"]["members"].to_string().contains("r_restroom");
        let stay = events.iter().find(holds).unwrap();
        stay["id"].as_str().unwrap().to_string()
    };
    let clear = |e: &Env| -> Vec<Value> {
        let alex = h_id(e, "Alex Example");
        let v = views_of(e, &alex).0["private"]["clear_events"].clone();
        v.as_array().cloned().unwrap_or_default()
    };
    assert!(clear(&e).contains(&json!(stay)));
    // The event itself.
    e.ok(&["private", "mark", &stay]);
    assert_eq!(says(&t), [false, false]);
    assert!(clear(&e).is_empty());
    e.ok(&["private", "reset", &stay]);
    assert_eq!(says(&t), [true, true]);
    // One of its members, in an event the household says is open.
    e.ok(&["private", "unmark", &stay]);
    e.ok(&["private", "mark", "r_restlabaaaaaaaaaaaaa"]);
    assert!(
        !e.ok(&["private", "list", "--person", "Alex", "--limit", "50"])["items"]
            .to_string()
            .contains(&stay)
    );
    assert_eq!(says(&t), [false, false]);
    assert!(clear(&e).is_empty());
    e.ok(&["private", "reset", "r_restlabaaaaaaaaaaaaa"]);
    assert_eq!(says(&t), [true, true]);
    // What is private of theirs does not read.
    let marks = e.records().join("Alex Example/marks.json");
    let kept = std::fs::read(&marks).unwrap();
    std::fs::write(&marks, "{").unwrap();
    assert_eq!(says(&t), [false, false]);
    std::fs::write(&marks, kept).unwrap();
    assert_eq!(says(&t), [true, true]);
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Another person's paper in an event (X2), and the event of theirs it tells
/// of (X1), are judged as theirs: one that is private is in no answer about
/// this person, nor about the household.
#[test]
fn what_an_event_shows_of_another_person_is_judged_as_theirs() {
    let e = Env::new("linked");
    linked_household(&e);
    let t = e.tools();
    let events = |person: Option<&str>| events_in(&t, person);
    let holding = |list: &[Value], id: &str| -> Value {
        let mut all = list.iter();
        let of = all.find(|e| e["fields"]["members"].to_string().contains(id));
        of.unwrap().clone()
    };
    let paper = "d_misfiledaaaaaaaaaaaa";
    let visit = "r_shoulderaaaaaaaaaaaa";
    let before = events(Some("Alex"));
    let shoulder = holding(&before, paper);
    assert!(shoulder["fields"]["members"].to_string().contains(visit));
    let stay = before.iter().find(|e| !e["fields"]["links"].is_null());
    let stay = stay.unwrap();
    let links = stay["fields"]["links"].as_array().unwrap();
    let born = links[0]["event"].as_str().unwrap();

    e.ok(&["private", "mark", paper]);
    e.ok(&["private", "mark", born]);
    for person in [None, Some("Alex")] {
        let list = events(person);
        let shoulder = holding(&list, visit);
        assert!(!shoulder.to_string().contains(paper), "{shoulder}");
        assert!(
            shoulder["fields"].get("private_members").is_none(),
            "{shoulder}"
        );
        let mut all = list.iter();
        let stay = all.find(|e| e["id"] == stay["id"]).unwrap();
        assert!(!stay.to_string().contains(born), "{stay}");
        let left = stay["fields"]["links"].as_array().map_or(0, Vec::len);
        assert_eq!(left, links.len() - 1, "{stay}");
    }
    // What is private of this person's own is in an answer about them.
    e.ok(&["private", "mark", visit]);
    let shoulder = holding(&events(Some("Alex")), visit);
    assert!(!shoulder.to_string().contains(paper), "{shoulder}");
    let listed = events(None);
    assert!(listed.iter().all(|e| !e.to_string().contains(visit)));
    // While what is private of theirs does not read, none of theirs is, and
    // the page says why.
    let marks = e.records().join("Robin Example/marks.json");
    let kept = std::fs::read(&marks).unwrap();
    std::fs::write(&marks, "{").unwrap();
    let as_form = |person: &str, form: &str| -> Value {
        let args = json!({"kind": "events", "person": person, "limit": 50,
            "response_format": form});
        assert_fits(&t, RECORDS, &call(&t, RECORDS, args)).clone()
    };
    let about = |person: &str| as_form(person, "detailed");
    // A page that shows no member says nothing of those left out.
    let v = as_form("Alex", "concise");
    assert!(v.get("warnings").is_none(), "{v}");
    let v = about("Alex");
    for e in v["items"].as_array().unwrap() {
        assert!(e["fields"].get("links").is_none(), "{e}");
        assert!(!e.to_string().contains(paper), "{e}");
    }
    let warnings = v["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["code"], "private-marks-unreadable");
    assert_eq!(
        warnings[0]["message"],
        "Which of Robin Example's items are private is not known (their marks.json does not \
         read): the events on this page leave out Robin Example's documents and events. Ask \
         about Robin Example for them"
    );
    std::fs::write(&marks, kept).unwrap();
    assert!(about("Alex").get("warnings").is_none());
    // Theirs is, in one about them.
    let r = call(
        &t,
        RECORDS,
        json!({"kind": "documents", "person": "Robin", "limit": 50}),
    );
    assert!(assert_fits(&t, RECORDS, &r).to_string().contains(paper));
    let _ = std::fs::remove_dir_all(&e.root);
}

/// The folders of the raw files a fixture names: it has none of those.
fn raw_folders(e: &Env, dir: &Path) {
    let v: Value = serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    let records = v["records"].as_array().unwrap().iter();
    let of = records.flat_map(|r| r["provenance"].as_array().unwrap());
    let documents = v["documents"].as_array().unwrap().iter();
    for p in of.chain(documents.map(|d| &d["provenance"])) {
        if let Some((folder, _)) = p["raw_path"].as_str().and_then(|r| r.rsplit_once('/')) {
            std::fs::create_dir_all(e.records().join(folder)).unwrap();
        }
    }
}

/// Every file of the folder.
fn folder_files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for f in std::fs::read_dir(dir).unwrap() {
        let path = f.unwrap().path();
        if path.is_dir() {
            out.extend(folder_files(&path));
        } else {
            out.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    out
}

/// One of a person's views as an earlier medrec made it: changed, or not there.
fn view_before(e: &Env, pid: &str, name: &str, change: impl FnOnce(&mut Value) -> bool) {
    view_by("0.9.5", e, pid, name, change);
}

/// The same of any medrec.
fn view_by(medrec: &str, e: &Env, pid: &str, name: &str, change: impl FnOnce(&mut Value) -> bool) {
    let views = e.records().join("views");
    let read = |p: &Path| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    let mut all = read(&views.join("views.json"));
    all["medrec"] = medrec.into();
    let (stem, ext) = name.split_once('.').unwrap();
    let stored = |md5: &str| views.join(pid).join(format!("{stem}.{}.{ext}", &md5[..12]));
    let files = all["people"][pid]["files"].as_object_mut().unwrap();
    let md5 = files.remove(name).unwrap();
    let path = stored(md5.as_str().unwrap());
    let mut v = read(&path);
    if change(&mut v) {
        let bytes = serde_json::to_vec(&v).unwrap();
        let md5 = medrec::hash::md5_hex(&bytes);
        files.insert(name.into(), md5.clone().into());
        std::fs::write(stored(&md5), bytes).unwrap();
    }
    std::fs::write(views.join("views.json"), serde_json::to_vec(&all).unwrap()).unwrap();
}

/// What a dry run of the reindex counts for a person, and that it writes
/// nothing.
fn changes_of(e: &Env, pid: &str) -> Value {
    let before = folder_files(&e.records());
    let v = e.ok(&["reindex", "--dry-run"]);
    assert!(
        folder_files(&e.records()) == before,
        "a dry run writes nothing"
    );
    assert_eq!(v["fresh"], true);
    let mut people = v["people"].as_array().unwrap().iter();
    people.find(|p| p["person"] == pid).unwrap()["views"].clone()
}

const NONE: fn() -> Value = || json!({"added": 0, "removed": 0, "changed": 0});

/// A dry run of the reindex counts what each person's views would say
/// otherwise, against those the folder has.
#[test]
fn a_dry_run_counts_what_would_be_private() {
    let e = Env::new("counted");
    let dir = fixture_household(&e, "questionnaires", &["index.json"]);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    e.ok(&["views", "write"]);
    let v = changes_of(&e, &alex);
    assert_eq!(v["against"], env!("CARGO_PKG_VERSION"), "{v}");
    assert_eq!(v["stale"], false, "{v}");
    let private = v["private"].as_object().unwrap();
    let nothing = |n: &Value| *n == json!({}) || *n == json!(0);
    assert!(private.values().all(nothing), "{v}");
    for list in ["events", "bills", "worth_a_call", "not_billed"] {
        assert_eq!(v[list], NONE(), "{v}");
    }
    // As a medrec that knew no questionnaire, and held private an open result,
    // and a result and an event that are not there now.
    view_before(&e, &alex, "private.json", |v| {
        for list in ["records", "documents"] {
            let map = v[list].as_object_mut().unwrap();
            let by = ["test", "words", "members"];
            map.retain(|_, why| by.iter().all(|from| why["from"] != *from));
        }
        let why = json!({"area": "household", "from": "household"});
        v["records"]["r_sunlightaaaaaaaaaaaa"] = why.clone();
        v["records"]["r_nolongeraaaaaaaaaaaa"] = why.clone();
        v["events"]["e_nolongeraaaaaaaaaaaa"] = why;
        true
    });
    let v = changes_of(&e, &alex);
    assert_eq!(v["against"], "0.9.5");
    let want = json!({
        "added": {"document": 1, "report": 1, "result": 13},
        "added_by": {"members": 1, "test": 13, "words": 1},
        "questionnaires": {"anxiety": 2, "depression": 6},
        "questionnaires_one_of_a_kind": 6,
        "opened": {"result": 1},
        "gone": {"event": 1, "record": 1},
        "given": {},
        "clinician": {},
        "clinician_day": 0,
        "clinician_linked": 0,
        "clinician_performer": 0,
        "parts": {},
    });
    assert_eq!(v["private"], want);
    // Of one person's records, the others' views are counted too: a run makes
    // everyone's again.
    let other = h_id(&e, "Robin Testperson");
    let one = e.ok(&["reindex", "--dry-run", "--person", &other]);
    assert_eq!(one["people"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["people"][0]["person"], *other);
    let others = one["others"].as_array().unwrap().iter();
    let of = |o: &&Value| o["person"] == *alex;
    assert_eq!(others.clone().find(of).unwrap()["views"], v, "{one}");
    assert_eq!(others.clone().filter(of).count(), 1);
    let all = e.ok(&["reindex", "--dry-run"]);
    assert!(all.get("others").is_none(), "{all}");
    let everyone = all["people"].as_array().unwrap().len();
    assert_eq!(others.count() + 1, everyone);
    let out = e.run(&["reindex", "--dry-run", "--person", &other]);
    let text = String::from_utf8(out.stdout).unwrap();
    let (own, others) = text.split_once("\nthe others' records are not").unwrap();
    for (part, id) in [(own, &other), (others, &alex)] {
        assert!(part.contains(&format!("\n{id}: in the views")), "{text}");
    }
    // No name, id, date or kind there is one of.
    let text = v.to_string();
    let words = [
        "r_f", "r_l", "r_n", "r_s", "d_a", "d_s", "e_n", "p_a", "2024", "suicide", "alcohol",
        "Alex",
    ];
    for word in words {
        assert!(!text.contains(word), "{word}: {text}");
    }
    let out = e.run(&["reindex", "--dry-run"]);
    let text = String::from_utf8(out.stdout).unwrap();
    for line in [
        "in the views (against medrec 0.9.5's)",
        "private, more: 1 document, 1 report, 13 result",
        "private before, open now: 1 result",
        "their questionnaires: 2 anxiety, 6 depression, 6 of a kind there is one of",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    // The run it counts for: the index is as it was, and the views are made
    // again under these rules, with what was counted.
    let (index, then) = (std::fs::read(dir.join("index.json")).unwrap(), v);
    e.ok(&["reindex"]);
    assert_eq!(std::fs::read(dir.join("index.json")).unwrap(), index);
    let (files, _) = views_of(&e, &alex);
    for id in ["r_sunlightaaaaaaaaaaaa", "r_nolongeraaaaaaaaaaaa"] {
        assert!(files["private"]["records"].get(id).is_none(), "{id}");
    }
    let private = ["records", "documents"].map(|k| files["private"][k].as_object().unwrap());
    let by = |m: &&Value| {
        ["test", "words", "members"]
            .iter()
            .any(|from| m["from"] == *from)
    };
    let asked: usize = private.iter().map(|m| m.values().filter(by).count()).sum();
    let counted = then["private"]["added"].as_object().unwrap().values();
    let counted: u64 = counted.map(|n| n.as_u64().unwrap()).sum();
    assert_eq!(asked as u64, counted);
    let v = changes_of(&e, &alex);
    assert_eq!(v["against"], env!("CARGO_PKG_VERSION"), "{v}");
    let private = v["private"].as_object().unwrap();
    assert!(private.values().all(nothing), "{v}");
    let out = e.run(&["reindex", "--dry-run"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\n  nothing counted\n"), "{text}");
    // A build of the same version whose rules are others', and the same files:
    // what is counted is made.
    view_by(env!("CARGO_PKG_VERSION"), &e, &alex, "private.json", |v| {
        v["records"]["r_sunlightaaaaaaaaaaaa"] = json!({"area": "household", "from": "household"});
        true
    });
    let v = changes_of(&e, &alex);
    assert_eq!(v["private"]["opened"], json!({"result": 1}), "{v}");
    e.ok(&["reindex"]);
    let v = changes_of(&e, &alex);
    assert_eq!(v["private"]["opened"], json!({}), "{v}");
    // A file the views were not made from.
    e.ok(&["private", "mark", "r_sunlightaaaaaaaaaaaa"]);
    view_before(&e, &alex, "private.json", |_| true);
    let marks = dir.join("marks.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    m["private"] = json!([]);
    std::fs::write(&marks, serde_json::to_vec(&m).unwrap()).unwrap();
    let v = changes_of(&e, &alex);
    assert_eq!(v["stale"], true, "{v}");
    // It, and the panel whose other result is private.
    assert_eq!(v["private"]["opened"], json!({"result": 2}), "{v}");
    // Views that are named and not there are no views to count against.
    let views = e.records().join("views");
    let all: Value =
        serde_json::from_slice(&std::fs::read(views.join("views.json")).unwrap()).unwrap();
    let md5 = all["people"][&alex]["files"]["bills.json"]
        .as_str()
        .unwrap();
    let stored = views.join(&alex).join(format!("bills.{}.json", &md5[..12]));
    let kept = std::fs::read(&stored).unwrap();
    for torn in [None, Some(&b"{}"[..])] {
        match torn {
            Some(bytes) => std::fs::write(&stored, bytes).unwrap(),
            None => std::fs::remove_file(&stored).unwrap(),
        }
        let out = e.run(&["reindex", "--dry-run"]);
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success() && said.contains("has no bills.json"),
            "{said}"
        );
        assert!(out.stdout.is_empty(), "nothing is counted");
    }
    std::fs::write(&stored, kept).unwrap();
    // Nor is a view of another shape the same as none.
    view_before(&e, &alex, "standing.json", |v| {
        v["records"] = json!([]);
        true
    });
    let out = e.run(&["reindex", "--dry-run"]);
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(
        !out.status.success()
            && said.contains(&format!("views/{alex}/standing.json has another shape"))
            && said.contains("views write --all"),
        "{said}"
    );
    assert!(out.stdout.is_empty(), "nothing is counted");
    // Nor is an index of the views that does not read, or is no medrec's.
    let kept = std::fs::read(views.join("views.json")).unwrap();
    let again = "`medrec views write` makes it again";
    for (torn, remedy) in [
        (&b"{"[..], again),
        (br#"{"schema": "another/v1"}"#, again),
        (br#"{"schema": "medrec-views/v3"}"#, "upgrade"),
        (
            br#"{"schema": "medrec-views/v10", "people": []}"#,
            "upgrade",
        ),
    ] {
        std::fs::write(views.join("views.json"), torn).unwrap();
        let out = e.run(&["reindex", "--dry-run"]);
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success() && said.contains("views/views.json is") && said.contains(remedy),
            "{said}"
        );
        assert!(out.stdout.is_empty(), "nothing is counted");
    }
    std::fs::write(views.join("views.json"), kept).unwrap();
    // A folder with no views: all there is would be added.
    std::fs::remove_dir_all(e.records().join("views")).unwrap();
    let v = changes_of(&e, &alex);
    assert!(v["against"].is_null() && v["stale"] == false, "{v}");
    let want = json!({
        "claim": 1, "condition": 2, "document": 2, "event": 1, "report": 1, "result": 13,
    });
    assert_eq!(v["private"]["added"], want, "{v}");
    assert_eq!(v["private"]["opened"], json!({}), "{v}");
    assert_eq!(v["private"]["gone"], json!({}), "{v}");
    let out = e.run(&["reindex", "--dry-run"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("there are no views yet"), "{text}");
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Before it, a list of current ones was those whose status was no end.
#[test]
fn a_dry_run_counts_what_would_be_current_and_about_another() {
    let e = Env::new("counted-current");
    let dir = fixture_household(&e, "standing", &["index.json"]);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    e.ok(&["views", "write"]);
    let v = changes_of(&e, &alex);
    for kind in ["allergy", "condition", "medication"] {
        assert_eq!(v["current"][kind], NONE(), "{v}");
    }
    view_before(&e, &alex, "standing.json", |_| false);
    let v = changes_of(&e, &alex);
    let moved = |added: u64, removed: u64, by: Value| json!({"added": added, "removed": removed, "changed": 0, "removed_by": by});
    // Each by its source and what its words say (0.9.16).
    let want = json!({
        "allergy": moved(2, 2, json!({"fakeprov: in_error": 1, "fakeprov: verification_refuted": 1})),
        "condition": moved(1, 6, json!({"fakeprov: abatement": 1, "fakeprov: in_error": 1,
            "fakeprov: verification_refuted": 1, "fakeprov: visit_diagnosis": 3})),
        "medication": moved(1, 6, json!({"fakeprov: draft": 1, "fakeprov: ended_by_date": 3,
            "fakeprov: on_hold": 1, "fakeprov: status_not-taken": 1})),
    });
    assert_eq!(v["current"], want);
    let want = json!({"allergy": 1, "condition": 1, "event": 1, "medication": 2, "result": 1});
    assert_eq!(v["in_error"], want);
    let _ = std::fs::remove_dir_all(&e.root);

    let e = Env::new("counted-about");
    let dir = fixture_household(&e, "questionnaires", &["index.json"]);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    e.ok(&["views", "write"]);
    let born = |day: &str| {
        let path = e.records().join("household.json");
        let mut h: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for p in h["people"].as_array_mut().unwrap() {
            if p["id"] == alex.as_str() {
                p["birth_date"] = day.into();
            }
        }
        std::fs::write(&path, serde_json::to_vec(&h).unwrap()).unwrap();
    };
    born("2023-12-04");
    let v = changes_of(&e, &alex);
    // A panel of two such is one too.
    let want = json!({"said": 0, "by_age": 9, "listing": 1, "documents": 2});
    assert_eq!(v["about_another"], want);
    let want = json!({"document": 2, "report": 1, "result": 9});
    assert_eq!(v["private"]["gone"], want);
    assert_eq!(v["private"]["opened"], json!({}));
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Bills, what is worth a call, and the money of events that would be
/// otherwise.
#[test]
fn a_dry_run_counts_the_money_that_would_move() {
    let e = Env::new("counted-money");
    let dir = fixture_household(&e, "errors", ERRORS);
    raw_folders(&e, &dir);
    let alex = h_id(&e, "Alex Testperson");
    e.ok(&["views", "write"]);
    view_before(&e, &alex, "bills.json", |v| {
        let mut bill = v["bills"][EYE_BILL].clone();
        bill["left"] = "10.00".into();
        v["bills"] = json!({EYE_BILL: bill.clone(), SKIN_BILL: bill});
        v["worth_a_call"][0]["reason"] = "asks_more".into();
        v["not_billed"][0]["you_owe"] = "50.00".into();
        true
    });
    view_before(&e, &alex, "events.json", |v| {
        let events = v["events"].as_array_mut().unwrap();
        let mut each = events.iter_mut().filter(|e| e.get("money").is_some());
        let e = each.next().unwrap();
        e["money"]["you_owe"] = "50.00".into();
        let mut gone = e.clone();
        gone["id"] = "e_nolongeraaaaaaaaaaaa".into();
        events.push(gone);
        events[1]["title"] = "Of other words".into();
        true
    });
    let v = changes_of(&e, &alex);
    let moved = |added: u64, removed: u64, changed: u64| json!({"added": added, "removed": removed, "changed": changed});
    let counts = |m: &Value| {
        moved(
            m["added"].as_u64().unwrap(),
            m["removed"].as_u64().unwrap(),
            m["changed"].as_u64().unwrap(),
        )
    };
    assert_eq!(counts(&v["bills"]), moved(0, 1, 1), "{v}");
    assert_eq!(counts(&v["worth_a_call"]), moved(1, 1, 0), "{v}");
    assert_eq!(counts(&v["not_billed"]), moved(0, 0, 1), "{v}");
    assert_eq!(v["events"], moved(0, 1, 1), "{v}");
    // What became of each, and which fields moved (0.9.16).
    assert_eq!(v["bills"]["removed_by"], json!({"gone": 1}));
    assert_eq!(v["bills"]["changed_by"], json!({"left": 1}));
    assert_eq!(
        v["worth_a_call"]["removed_by"],
        json!({"asks_more: bill otherwise": 1})
    );
    assert_eq!(v["not_billed"]["changed_by"], json!({"you_owe": 1}));

    // The amounts go only to a new file of the owner's alone.
    use std::os::unix::fs::PermissionsExt;
    let to = e.root.join("amounts.json");
    let to_s = to.to_str().unwrap();
    e.ok(&["reindex", "--dry-run", "--amounts-to", to_s]);
    assert_eq!(
        std::fs::metadata(&to).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let a: Value = serde_json::from_slice(&std::fs::read(&to).unwrap()).unwrap();
    assert_eq!(a["schema"], "medrec-dry-run-amounts/v1");
    let rows: Vec<&Value> = a["people"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["amounts"].as_array().unwrap())
        .collect();
    assert!(
        rows.iter().any(|r| r["list"] == "bills"
            && r["changed_by"] == json!(["left"])
            && r["before"]["left"] == "10.00"),
        "{a}"
    );
    let text = String::from_utf8(std::fs::read(&to).unwrap()).unwrap();
    assert!(
        !text.contains("\"d_") && !text.contains("\"e_") && !text.contains("Alex"),
        "{text}"
    );
    // Never over a file that is there, and never without --dry-run.
    let out = e.run(&["reindex", "--dry-run", "--amounts-to", to_s]);
    assert_eq!(out.status.code(), Some(2));
    let out = e.run(&[
        "reindex",
        "--amounts-to",
        e.root.join("other.json").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&e.root);
}

/// Papers filed before every source of one was kept, and open items with a
/// private part.
#[test]
fn a_dry_run_counts_papers_and_private_parts() {
    let (e, alex) = parts_household("counted-parts");
    let h = std::fs::read(e.records().join("household.json")).unwrap();
    let h: Value = serde_json::from_slice(&h).unwrap();
    let mut people = h["people"].as_array().unwrap().iter();
    let found = people.find(|p| p["id"] == alex.as_str()).unwrap();
    let dir = e.records().join(found["folder"].as_str().unwrap());
    raw_folders(&e, &dir);
    let path = dir.join("index.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for (d, by) in
        (v["documents"].as_array_mut().unwrap().iter_mut()).zip(["medrec 0.9.5", "medrec 0.8.3"])
    {
        d["provenance"]["filed_by"] = by.into();
    }
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let v = changes_of(&e, &alex);
    let none = json!({});
    let want = json!({"filed_before": 2, "source_found": 0, "fields": none,
        "fields_private_by_paper": none, "fields_private_by_content": none});
    assert_eq!(v["papers"], want);
    let want = json!({"claim": 9, "document": 3, "event": 9});
    assert_eq!(v["private"]["parts"], want);
    let _ = std::fs::remove_dir_all(&e.root);
}

/// A person's schedule needs CDC's table, which is refused until accepted
/// where its file is not the recorded one; then the command, the views and
/// the records tool give the routine doses by age beside those on file, with
/// the table's version and date beside each, and nothing said due.
#[test]
fn a_schedule_is_the_routine_doses_by_age_beside_those_on_file() {
    let e = Env::new("schedule");
    household(&e);
    let robin = h_id(&e, "Robin Testperson");
    let t = e.tools();
    let warned = |v: &Value, code: &str| -> Vec<String> {
        let all = v["warnings"].as_array().into_iter().flatten();
        all.filter(|w| w["code"] == code)
            .map(|w| w["message"].as_str().unwrap().to_string())
            .collect()
    };

    // No table, no schedule.
    let out = e.run(&["schedule", "--person", "Robin"]);
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("medrec tables fetch cdsi"));
    let r = call(&t, RECORDS, json!({"kind": "schedule", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    assert_eq!(v["items"], json!([]));
    assert_eq!(warned(&v, "no-schedule").len(), 1, "{v}");
    let (files, views) = views_of(&e, &robin);
    assert!(!files.contains_key("schedule"));
    assert!(views.get("schedule_tables").is_none(), "{views}");

    // An archive that is not the recorded one is refused, and kept on the
    // person's word.
    let zip = e.root.join("cdsi.zip");
    let bytes = medrec::testdata::cdsi_archive();
    std::fs::write(&zip, &bytes).unwrap();
    let sha = medrec::hash::sha256_hex(&bytes);
    let path = zip.to_str().unwrap();
    let out = e.run(&["tables", "fetch", "cdsi", "--file", path]);
    assert_eq!(out.status.code(), Some(6));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains(&format!("--accept {sha}")), "{said}");
    let kept = e.ok(&["tables", "fetch", "cdsi", "--file", path, "--accept", &sha]);
    assert_eq!(kept["items"][0]["accepted"], true, "{kept}");
    let listed = e.ok(&["tables", "list"]);
    let rows = listed["items"].as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == "cdsi").unwrap();
    assert_eq!(
        (&row["state"], &row["version"], &row["date"]),
        (&json!("ready"), &json!("0.1"), &json!("2026-09-08")),
        "{row}"
    );

    // The command: each group's routine doses, the one on file beside them,
    // matched to none.
    let v = e.ok(&["schedule", "--person", "Robin"]);
    let s = &v["people"][0];
    assert_eq!(s["schema"], "medrec-schedule/v1");
    assert_eq!(s["birth_date"], "2020-02-02");
    let groups: Vec<&str> = s["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["group"].as_str().unwrap())
        .collect();
    assert_eq!(groups, ["Examplitis", "Samplepox"]);
    let dose = &s["groups"][0]["lines"][0]["doses"][0];
    assert_eq!(
        (&dose["age"], &dose["date"], &dose["sources"][0]["version"]),
        (&json!("2 months"), &json!("2020-04-02"), &json!("0.1"))
    );
    // Robin's records begin the day after the birth.
    assert_eq!(dose["before_records"], false);
    // The stream's vaccine has a CVX code the invented table does not place.
    assert_eq!(
        s["not_placed"][0]["why"],
        "a CVX code the schedule does not place"
    );
    let text = e.run(&["--profile", "home", "schedule", "--person", "Robin"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains(
            "  Dose 1: recommended at 2 months: Apr 2, 2020 (CDC CDSi 0.1, Sep 8, 2026)\n"
        ),
        "{text}"
    );
    for word in ["due", "overdue", "missed"] {
        assert!(!text.contains(word), "{word}");
    }

    // The views: the same document, and the table that made it.
    let (files, views) = views_of(&e, &robin);
    assert_eq!(files["schedule"], *s);
    assert_eq!(views["schedule_tables"], format!("cdsi {sha}"));

    // The records tool: one item per group, of a person alone.
    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "schedule", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let items = v["items"].as_array().unwrap();
    let titles: Vec<&str> = items.iter().map(|i| i["title"].as_str().unwrap()).collect();
    assert_eq!(
        titles,
        [
            "Examplitis",
            "Samplepox (Samplepox A, Samplepox B, Samplepox C)",
            "On file, in no group"
        ]
    );
    assert_eq!(items[0]["kind"], "schedule");
    assert!(items[0]["detail"]
        .as_str()
        .unwrap()
        .starts_with("Dose 1: recommended at 2 months: Apr 2, 2020 (CDC CDSi 0.1"));
    // A row has no date of its own: each dose's is in its words.
    assert!(
        items[0].get("date").is_none_or(Value::is_null),
        "{}",
        items[0]
    );
    assert!(warned(&v, "no-schedule").is_empty());
    for args in [
        json!({"kind": "schedule"}),
        json!({"kind": "schedule", "person": "Robin", "active": true}),
        json!({"kind": "schedule", "person": "Robin", "since": "2021-01-01"}),
        json!({"kind": "schedule", "person": "Robin", "until": "2021-01-01"}),
    ] {
        assert!(call(&t, RECORDS, args).is_error());
    }

    // A private dose on file: out of the view, and in the answer about the
    // person with its row marked private.
    let vaccine = s["not_placed"][0]["id"].as_str().unwrap().to_string();
    e.ok(&["private", "mark", &vaccine]);
    let (files, _) = views_of(&e, &robin);
    assert!(!files["schedule"].to_string().contains(&vaccine));
    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "schedule", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let items = v["items"].as_array().unwrap();
    let last = items.last().unwrap();
    assert_eq!(last["title"], "On file, in no group");
    assert!(last["private"].is_string(), "{last}");
    assert!(items[0]["private"].is_null(), "{}", items[0]);

    // No birth date, no schedule: the answer says so.
    e.ok(&["people", "add", "Sam Testperson"]);
    let r = call(&t, RECORDS, json!({"kind": "schedule", "person": "Sam"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    assert_eq!(v["items"], json!([]));
    let said = warned(&v, "no-birth-date");
    assert_eq!(said.len(), 1, "{v}");
    assert!(said[0].contains("--birth-date"), "{said:?}");
}

/// A paper's follow-ups and drugs are read from its labeled lines, a run
/// gives them to papers filed before, and each is private by its paper or by
/// what it says: held in every answer that names no person, and named in one
/// that does.
#[test]
fn a_papers_follow_ups_and_drugs_are_read_and_held_by_what_they_say() {
    let e = Env::new("papers");
    let dir = fixture_household(&e, "papers", &["index.json", "text.json"]);
    let alex = h_id(&e, "Alex Testperson");
    let id = |n: &str| format!("d_{n}{}", "a".repeat(20))[..22].to_string();
    let medicine = "r_exampleprofenaaaaaaa";

    // Filed by a medrec that did not read them: a dry run counts what a run
    // would, by field, by its paper and by what each says.
    let papers = changes_of(&e, &alex)["papers"].clone();
    assert_eq!(
        papers["fields"],
        json!({"follow_up": 7, "drugs": 2}),
        "{papers}"
    );
    assert_eq!(papers["fields_private_by_paper"], json!({"follow_up": 1}));
    assert_eq!(
        papers["fields_private_by_content"],
        json!({"follow_up": 2, "drugs": 1})
    );
    // What is held back never rests on the index's fields, which an older
    // medrec drops: the views of papers it filed hold the same lines.
    let (unread, _) = views_of(&e, &alex);
    let r = e.ok(&["reindex"]);
    assert_eq!(r["paper_fields"], 4, "{r}");

    let (files, _) = views_of(&e, &alex);
    assert_eq!(unread["private"]["parts"], files["private"]["parts"]);
    let docs = files["documents"].as_array().unwrap().clone();
    let doc = |n: &str| docs.iter().find(|d| d["id"] == id(n)).unwrap().clone();
    let visit = doc("visit")["fields"].clone();
    assert_eq!(
        visit["follow_up"][0],
        json!({"words": "in 2 weeks with Dr. Pat Sample.", "date": "2025-03-24",
            "dated": "relative", "with": ["Dr. Pat Sample"], "lines": [[36, 41]]})
    );
    let drug = &visit["drugs"][0];
    assert_eq!(drug["drug"], "Exampleprofen 200 mg tablet");
    assert_eq!(drug["directions"], "1 tablet by mouth twice daily");
    assert_eq!(drug["ndc"], "00000000101");
    assert_eq!(drug["medicine"], medicine);
    let discharge = doc("discharge")["fields"]["follow_up"].clone();
    assert_eq!(discharge[0]["date"], "2025-04-20");
    assert_eq!(discharge[0]["dated"], "resolved");
    assert_eq!(discharge[1]["words"], "as needed.");
    assert!(discharge[1].get("date").is_none(), "{discharge}");
    for n in ["held", "bill"] {
        assert!(doc(n).get("fields").is_none(), "{n}");
    }

    // An open paper's fields that are private by what they say: their lines
    // are among its private lines, and the one that says nothing is not. The
    // views have that one alone, so that no reader of an older contract shows
    // the others; the index has them all.
    let private = &files["private"];
    assert!(private["documents"].get(id("counsel")).is_none());
    assert!(private["documents"].get(id("private")).is_some());
    let places = private["parts"][id("counsel")]["text"]
        .as_array()
        .unwrap()
        .clone();
    let index: Value =
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    let mut filed = index["documents"].as_array().unwrap().iter();
    let counsel = filed.find(|d| d["id"] == id("counsel")).unwrap()["fields"].clone();
    let open = counsel["follow_up"][2].clone();
    assert_eq!(doc("counsel")["fields"], json!({"follow_up": [open]}));
    let held = |x: &Value| {
        let lines = x["lines"].as_array().unwrap();
        lines.iter().all(|l| places.contains(l))
    };
    for x in [
        &counsel["follow_up"][0],
        &counsel["follow_up"][1],
        &counsel["drugs"][0],
    ] {
        assert!(held(x), "{x}");
    }
    assert!(!held(&counsel["follow_up"][2]));

    let t = e.tools();
    let fields = |n: &str, person: Option<&str>| {
        let mut args = json!({"id": id(n)});
        if let Some(p) = person {
            args["person"] = p.into();
        }
        let r = call(&t, DOCUMENT, args);
        assert_fits(&t, DOCUMENT, &r)["labeled"].clone()
    };
    assert_eq!(
        fields("counsel", None),
        json!(["Follow-up: in 3 months (2025-08-05, from the paper's date)"])
    );
    let named = fields("counsel", Some("Alex"));
    assert_eq!(named.as_array().unwrap().len(), 4, "{named}");
    assert!(named
        .to_string()
        .contains("Drug, from a paper: Camila 0.35 mg tablet: 1 tablet daily"));
    assert_eq!(
        fields("visit", None),
        json!([
            "Follow-up: in 2 weeks with Dr. Pat Sample. (2025-03-24, from the paper's date)",
            format!("Drug, from a paper: Exampleprofen 200 mg tablet: 1 tablet by mouth twice daily (NDC 00000000101; the person's medicine {medicine})"),
        ])
    );
    assert_eq!(
        fields("discharge", None),
        json!([
            "Follow-up: on Apr 20, sooner if fever. (2025-04-20, printed with no year)",
            "Follow-up: as needed.",
        ])
    );
    for v in every_answer(&t, None).into_values() {
        let v = v.to_string();
        for words in ["Placeholder Counseling", "F41.1", "Camila"] {
            assert!(!v.contains(words), "{words}");
        }
    }

    // `medrec documents` lists the whole, and no list of medicines has a drug
    // from a paper.
    let rows = e.ok(&["documents", "list"]);
    let rows = rows["items"].as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == id("counsel")).unwrap();
    assert_eq!(row["fields"]["drugs"][0]["drug"], "Camila 0.35 mg tablet");
    let row = rows.iter().find(|r| r["id"] == id("visit")).unwrap();
    assert_eq!(row["fields"]["drugs"][0]["medicine"], medicine);
    let summary = call(&t, SUMMARY, json!({"person": "Alex"}));
    let summary = assert_fits(&t, SUMMARY, &summary).to_string();
    assert!(summary.contains("Exampleprofen"), "{summary}");
    assert!(!summary.contains("Camila"), "{summary}");
}

/// A medicine has the numbers its fills work out to. An answer about the
/// whole household works them out without a private fill and lists none;
/// one about its person has them all.
#[test]
fn a_medicine_has_what_its_fills_work_out_to_and_private_fills_stay_out() {
    let e = Env::new("medicines");
    let dir = fixture_household(&e, "medicines", &["index.json", "marks.json"]);
    let t = e.tools();
    let ask = |args: Value| {
        let r = call(&t, RECORDS, args);
        assert!(!r.is_error(), "{}", r.text());
        assert_fits(&t, RECORDS, &r).clone()
    };
    let one = |v: &Value| -> Value {
        let items = v["items"].as_array().unwrap();
        let found = items.iter().find(|i| i["fields"]["derived"].is_object());
        found
            .unwrap_or_else(|| panic!("no medicine with numbers: {v}"))
            .clone()
    };
    let fills = |m: &Value| -> Vec<String> {
        let all = m["fields"]["fills"].as_array().into_iter().flatten();
        all.map(|f| f["record"].as_str().unwrap().to_string())
            .collect()
    };
    let wide = ask(json!({"kind": "medications", "response_format": "detailed"}));
    let m = one(&wide);
    assert_eq!(m["fields"]["derived"]["runs_out"], "2024-03-15", "{m}");
    assert!(m["fields"]["derived"].get("open").is_none(), "{m}");
    // Gaps between the open fills only.
    assert_eq!(m["fields"]["derived"]["gaps"][0]["days"], 9, "{m}");
    assert_eq!(
        m["fields"]["derived"]["gaps"].as_array().unwrap().len(),
        1,
        "{m}"
    );
    assert_eq!(
        fills(&m),
        ["r_fillfirstaaaaaaaaaa", "r_claimfillaaaaaaaaaa"]
    );
    assert!(
        !wide.to_string().contains("r_fillcontainedaaaaaa"),
        "{wide}"
    );
    let changes = m["fields"]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{m}");

    let own = ask(json!({"kind": "medications", "person": "Alex Testperson",
                         "response_format": "detailed"}));
    let m = one(&own);
    assert_eq!(m["fields"]["derived"]["runs_out"], "2024-04-08", "{m}");
    assert_eq!(fills(&m).len(), 3, "{m}");
    // A short answer has the numbers and no fills.
    let short = ask(json!({"kind": "medications", "person": "Alex Testperson"}));
    let m = one(&short);
    assert!(m["fields"].get("fills").is_none(), "{m}");

    // Two claims on the first fill's day, the second private: the fill is
    // private by it, and an answer about the household lists it not.
    let index = dir.join("index.json");
    let mut idx: Value = serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
    let records = idx["records"].as_array_mut().unwrap();
    let day = records
        .iter()
        .find(|r| r["id"] == "r_fillfirstaaaaaaaaaa")
        .unwrap()["date"]
        .clone();
    let claim = records
        .iter()
        .find(|r| r["id"] == "r_claimfillaaaaaaaaaa")
        .unwrap()
        .clone();
    for id in ["r_claimdayaaaaaaaaaaa", "r_claimdaybaaaaaaaaaa"] {
        let mut c = claim.clone();
        c["id"] = id.into();
        c["date"] = day.clone();
        records.push(c);
    }
    std::fs::write(&index, serde_json::to_vec(&idx).unwrap()).unwrap();
    let marks = dir.join("marks.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    v["private"].as_array_mut().unwrap().push(json!({
        "id": "o_hidesecondclaimaaaa", "item": "r_claimdaybaaaaaaaaaa",
        "private": true, "at": "2024-07-05T12:00:00Z"}));
    std::fs::write(&marks, serde_json::to_vec(&v).unwrap()).unwrap();
    let own = ask(json!({"kind": "medications", "person": "Alex Testperson",
                         "response_format": "detailed"}));
    let m = one(&own);
    let first = m["fields"]["fills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["record"] == "r_fillfirstaaaaaaaaaa")
        .unwrap_or_else(|| panic!("{m}"))
        .clone();
    assert_eq!(
        first["also_claims"],
        json!(["r_claimdaybaaaaaaaaaa"]),
        "{first}"
    );
    assert_eq!(first["private"], true, "{first}");
    let wide = ask(json!({"kind": "medications", "response_format": "detailed"}));
    let m = one(&wide);
    assert!(
        !fills(&m).contains(&"r_fillfirstaaaaaaaaaa".to_string()),
        "{m}"
    );
    assert!(
        !wide.to_string().contains("r_claimdaybaaaaaaaaaa"),
        "{wide}"
    );
    // The fixture as it was, for the next step.
    std::fs::write(
        &index,
        serde_json::to_vec(&{
            let mut i = idx.clone();
            i["records"].as_array_mut().unwrap().retain(|r| {
                r["id"] != "r_claimdayaaaaaaaaaaa" && r["id"] != "r_claimdaybaaaaaaaaaa"
            });
            i
        })
        .unwrap(),
    )
    .unwrap();

    // Its request private: the medicine is private whole, so an answer about
    // the household says nothing of it.

    let mut v: Value = serde_json::from_slice(&std::fs::read(&marks).unwrap()).unwrap();
    v["private"].as_array_mut().unwrap().push(json!({
        "id": "o_hiderequestaaaaaaaa", "item": "r_prescriptionaaaaaaa",
        "private": true, "at": "2024-07-05T12:00:00Z"}));
    std::fs::write(&marks, serde_json::to_vec(&v).unwrap()).unwrap();
    let wide = ask(json!({"kind": "medications", "response_format": "detailed"}));
    let items = wide["items"].as_array().unwrap();
    assert!(
        items.iter().all(|i| i["fields"].get("derived").is_none()),
        "{wide}"
    );
    assert!(!wide.to_string().contains("runs_out"), "{wide}");
}

#[test]
fn the_changes_kind_lists_each_update_and_holds_back_what_is_private() {
    let e = Env::new("changes");
    e.ok(&["init", e.records().to_str().unwrap()]);
    e.ok(&[
        "people",
        "add",
        "Robin Testperson",
        "--birth-date",
        "2020-02-02",
    ]);
    let import = |stream: &str, tag: &str| {
        e.with_provider(stream, tag).ok(&[
            "import",
            "--from",
            "fakeprov",
            "--from-profile",
            "adult1",
            "--patient",
            "pat-0001",
            "--person",
            "Robin",
        ]);
    };
    import(medrec::testdata::STREAM, "first");
    import(&medrec::testdata::stream_later(), "later");
    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "changes", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    assert!(items.iter().all(|i| i["kind"] == "change"), "{v}");
    let newest = &items[0];
    assert_eq!(newest["fields"]["by"]["cli"], "fakeprov", "{newest}");
    let condition = newest["fields"]["records"]["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "status")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The summary of the person counts the month's updates.
    let r = call(&t, SUMMARY, json!({"person": "Robin"}));
    let s = assert_fits(&t, SUMMARY, &r).clone();
    let section = s["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["section"] == "changes")
        .unwrap_or_else(|| panic!("{s}"))
        .clone();
    let name = section["items"][0]["name"].as_str().unwrap();
    assert!(name.starts_with("2 data updates since "), "{section}");
    // Nothing private: the answer about the whole household says what it
    // says when something is.
    let r = call(&t, RECORDS, json!({"kind": "changes"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    let before = v["warnings"].clone();
    assert!(v.to_string().contains("private-per-person"), "{v}");
    // Marked private, the condition is named in no answer about the whole
    // household, its change is not counted there, and the warnings are the
    // same as before.
    e.ok(&["private", "mark", &condition]);
    let r = call(&t, RECORDS, json!({"kind": "changes"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    assert!(!v.to_string().contains(&condition), "{v}");
    assert_eq!(v["warnings"], before, "{v}");
    let newest = &v["items"][0];
    assert!(newest["fields"].get("records").is_none(), "{newest}");
    let open = &newest["fields"]["open"]["counts"];
    assert!(open["changed"].get("condition").is_none(), "{newest}");
    assert_eq!(open["changed"]["result"], 1, "{newest}");
    // About the person, it is all there.
    let r = call(&t, RECORDS, json!({"kind": "changes", "person": "Robin"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    assert!(v.to_string().contains(&condition), "{v}");
    // A history that does not read: left out of the household's answer,
    // with a warning, and an error about the person.
    let state = e
        .records()
        .join("Robin Testperson")
        .join("changes")
        .join("state.json");
    std::fs::write(&state, "not json").unwrap();
    let r = call(&t, RECORDS, json!({"kind": "changes"}));
    let v = assert_fits(&t, RECORDS, &r).clone();
    assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
    assert!(v.to_string().contains("history-unreadable"), "{v}");
    let r = call(&t, RECORDS, json!({"kind": "changes", "person": "Robin"}));
    assert!(
        r.is_error() && r.text().contains("state.json"),
        "{}",
        r.text()
    );
    // The summary says so in a section of no line.
    let r = call(&t, SUMMARY, json!({"person": "Robin"}));
    let s = assert_fits(&t, SUMMARY, &r).clone();
    let section = s["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["section"] == "changes")
        .unwrap_or_else(|| panic!("{s}"))
        .clone();
    assert!(section["items"].as_array().unwrap().is_empty(), "{section}");
    assert!(
        section["note"].as_str().unwrap().contains("does not read"),
        "{section}"
    );
}

/// Whether a page carries the private line.
fn says_private_per_person(v: &Value) -> bool {
    let mut warnings = v["warnings"].as_array().into_iter().flatten();
    warnings.any(|w| w["code"] == "private-per-person")
}

/// The items of an answer that are a person's, as that person's own answer
/// shows them.
fn items_of(v: &Value, name: &str) -> Vec<Value> {
    let items = v["items"].as_array().into_iter().flatten();
    items.filter(|i| i["person"] == name).cloned().collect()
}

/// Where everyone who reads sees everything (0.9.21), an answer about the
/// whole household has each person's items as their own answer does:
/// private ones tagged, no part left out, no private line. One viewer who
/// keeps the private rules, or a viewer who does, keeps them for all.
#[test]
fn where_everyone_sees_everything_the_household_answer_holds_nothing_back() {
    let (e, _) = parts_household("sees");
    // Before: the private rules.
    let before = every_answer(&e.tools(), None);
    assert!(before.iter().any(|(_, v)| says_private_per_person(v)));

    // A dry run writes nothing, and says what would change in counts.
    let household = || std::fs::read(e.records().join("household.json")).unwrap();
    let was = household();
    let v = e.ok(&[
        "people",
        "sees",
        "Alex",
        "everything",
        "--add-account",
        "alex@example.com",
    ]);
    assert_eq!(v["schema"], "people-sees/v1");
    assert_eq!(
        (v["sees_before"].as_str(), v["sees"].as_str()),
        (Some("private-rules"), Some("everything"))
    );
    assert_eq!(
        (
            v["account_count_before"].as_u64(),
            v["account_count"].as_u64()
        ),
        (Some(0), Some(1))
    );
    assert_eq!(
        (v["changed"].as_bool(), v["written"].as_bool()),
        (Some(true), Some(false))
    );
    assert!(
        !v.to_string().contains("example.com"),
        "no address in the output: {v}"
    );
    assert_eq!(household(), was);
    for (person, account) in [("Alex", "alex@example.com"), ("Robin", "robin@example.com")] {
        let v = e.ok(&[
            "people",
            "sees",
            person,
            "everything",
            "--add-account",
            account,
            "--write",
        ]);
        assert_eq!(v["written"], true, "{v}");
    }
    assert_eq!(
        e.ok(&["people", "sees", "Alex", "everything", "--write"])["changed"],
        false
    );
    // No command prints an address back: a person's JSON counts them.
    let show = e.ok(&["people", "show", "Alex"]);
    assert_eq!(show["account_count"], 1, "{show}");
    assert!(show.get("accounts").is_none(), "{show}");
    let robin = e.ok(&["people", "show", "Robin"]);
    assert_eq!(robin["account_count"], 1, "{robin}");
    for args in [
        &["people", "list"][..],
        &["people", "show", "Alex"],
        &["people", "edit", "Alex"],
    ] {
        let v = e.ok(args);
        assert!(!v.to_string().contains("example.com"), "{args:?}: {v}");
        let text = e.run(args);
        assert!(
            !String::from_utf8_lossy(&text.stdout).contains("example.com"),
            "{args:?}"
        );
    }
    // One account signs in as one person.
    let taken = e.run(&[
        "people",
        "sees",
        "Robin",
        "--add-account",
        "ALEX@example.com",
        "--write",
    ]);
    assert_eq!(taken.status.code(), Some(2));
    let bad = e.run(&["people", "sees", "Robin", "--add-account", "not-an-address"]);
    assert_eq!(bad.status.code(), Some(2));
    assert_eq!(e.run(&["people", "sees", "Robin"]).status.code(), Some(2));

    // views.json carries the viewers, with their accounts.
    e.ok(&["views", "write"]);
    let index: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("views/views.json")).unwrap())
            .unwrap();
    let alex = h_id(&e, "Alex Testperson");
    assert_eq!(index["reader"], "0.12.0");
    assert_eq!(
        index["viewers"][&alex],
        json!({"sees": "everything", "accounts": [{"provider": "google", "email": "alex@example.com"}]})
    );
    assert_eq!(index["viewers"].as_object().unwrap().len(), 2);

    let t = e.tools();
    let shared = every_answer(&t, None);
    let own = every_answer(&t, Some("Alex"));
    let mut compared = 0;
    for (name, v) in &shared {
        assert!(!says_private_per_person(v), "{name}: {v}");
        let all = items_of(v, "Alex Testperson");
        if v["next_cursor"].is_null() && !all.is_empty() {
            assert_eq!(all, items_of(&own[name], "Alex Testperson"), "{name}");
            compared += 1;
        }
        for i in &all {
            assert!(i.get("not_shown").is_none(), "{name}: {i}");
        }
    }
    assert!(compared >= 10, "{compared} answers compared");
    let tagged = |m: &BTreeMap<String, Value>| {
        m.values()
            .flat_map(|v| v["items"].as_array().cloned().unwrap_or_default())
            .filter(|i| i.get("private").is_some())
            .count()
    };
    assert!(
        tagged(&shared) > tagged(&before),
        "private items are in, tagged"
    );
    // The whole text of a paper, asked for without a person.
    for (id, _) in PARTS.iter().filter(|(id, _)| id.starts_with("d_")) {
        let whole = call(&t, DOCUMENT, json!({"id": id, "person": "Alex"}));
        let open = call(&t, DOCUMENT, json!({"id": id}));
        assert_eq!(open.text(), whole.text(), "{id}");
    }

    // A viewer who keeps the private rules: answers for them keep them, and
    // so does every answer about the household.
    e.ok(&["people", "sees", "Robin", "private-rules", "--write"]);
    let robin = e.tools().with_viewer(Some("Robin".into()));
    let alex_as = e.tools().with_viewer(Some("Alex".into()));
    for (who, t) in [("household", e.tools()), ("Robin", robin)] {
        let v = every_answer(&t, None);
        assert_eq!(
            v.keys().filter(|k| says_private_per_person(&v[*k])).count(),
            before
                .keys()
                .filter(|k| says_private_per_person(&before[*k]))
                .count(),
            "{who}"
        );
        assert_eq!(tagged(&v), tagged(&before), "{who}");
    }
    assert_eq!(tagged(&every_answer(&alex_as, None)), tagged(&shared));
    // A viewer medrec does not know is an error, never the private rules
    // in silence.
    let nobody = e.tools().with_viewer(Some("Nobody Known".into()));
    let r = call(&nobody, RECORDS, json!({"kind": "conditions"}));
    assert!(r.is_error(), "{}", r.text());
    assert!(r.text().contains("Nobody Known"), "{}", r.text());
}

/// Where everyone sees everything, an event shows another person's private
/// paper and linked event, and the place of a private stay, in every answer.
#[test]
fn where_everyone_sees_everything_an_event_shows_each_persons_members() {
    let e = Env::new("linked-sees");
    linked_household(&e);
    let t = e.tools();
    let holding = |list: &[Value], id: &str| -> Value {
        let mut all = list.iter();
        let of = all.find(|e| e["fields"]["members"].to_string().contains(id));
        of.unwrap().clone()
    };
    let (paper, visit) = ("d_misfiledaaaaaaaaaaaa", "r_shoulderaaaaaaaaaaaa");
    let before = events_in(&t, Some("Alex"));
    let stay = before
        .iter()
        .find(|e| !e["fields"]["links"].is_null())
        .unwrap()
        .clone();
    let links = stay["fields"]["links"].as_array().unwrap().len();
    let born = stay["fields"]["links"][0]["event"]
        .as_str()
        .unwrap()
        .to_string();
    e.ok(&["private", "mark", paper]);
    e.ok(&["private", "mark", &born]);
    for p in ["Alex", "Robin"] {
        e.ok(&["people", "sees", p, "everything", "--write"]);
    }
    for person in [None, Some("Alex"), Some("Robin")] {
        let list = events_in(&t, person);
        if person != Some("Robin") {
            let shoulder = holding(&list, visit);
            assert!(
                shoulder.to_string().contains(paper),
                "{person:?}: {shoulder}"
            );
            let stay = list.iter().find(|x| x["id"] == stay["id"]).unwrap();
            assert!(stay.to_string().contains(&born), "{person:?}: {stay}");
            assert_eq!(stay["fields"]["links"].as_array().unwrap().len(), links);
        }
    }
    // A private stay keeps its place in the event that links to it.
    let (hospital, intake) = ("Example Harbor Hospital", "r_intakeoneaaaaaaaaaaa");
    let rest = {
        let holds = |x: &&Value| x["fields"]["members"].to_string().contains("r_restroom");
        before.iter().find(holds).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    e.ok(&["private", "mark", &rest]);
    for person in [None, Some("Robin")] {
        let events = events_in(&t, person);
        let holds = |x: &&Value| x["fields"]["members"].to_string().contains(intake);
        let event = events.iter().find(holds).unwrap();
        assert!(event.to_string().contains(hospital), "{person:?}: {event}");
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// `phrases` gives the household's rare names, one per line, and no generic
/// one; a folder that does not read says counts, never a name.
#[test]
fn phrases_are_the_households_rare_names_and_an_error_names_none() {
    let e = Env::new("phrases");
    household(&e);
    let out = e.run(&["phrases"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    for name in ["Alex Testperson", "Robin Testperson"] {
        assert!(lines.contains(&name), "{name}: {lines:?}");
    }
    for line in &lines {
        let words = line.split_whitespace().count();
        let chars = line.chars().filter(|c| c.is_alphanumeric()).count();
        assert!(words <= 6 && chars >= 5, "{line}");
        assert!(!line.eq_ignore_ascii_case("office visit"), "{line}");
    }
    let v = e.ok(&["phrases"]);
    assert_eq!(v["schema"], "phrases/v1");
    assert_eq!(v["count"].as_u64(), Some(lines.len() as u64));
    // A person's index that does not read: no phrase, and the error counts.
    let h: Value =
        serde_json::from_slice(&std::fs::read(e.records().join("household.json")).unwrap())
            .unwrap();
    let robin = h["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Robin Testperson")
        .unwrap()["folder"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(e.records().join(&robin).join("index.json"), "{").unwrap();
    let out = e.run(&["phrases"]);
    assert_eq!(out.status.code(), Some(5));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("1 of 2 people"), "{err}");
    assert!(
        !err.contains("Testperson") && !err.contains(&robin),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&e.root);
}

/// `medrec_records` kind `wearables` answers for one person: the last month
/// of what there is, or the days asked; nothing of it shows in the other
/// kinds' and tools' answers.
#[test]
fn wearables_answer_one_person_and_the_other_answers_leave_them_out() {
    let e = Env::new("wearables");
    household(&e);
    e.with_provider(&medrec::testdata::stream_with_wearables(), "worn")
        .ok(&[
            "import",
            "--from",
            "fakeprov",
            "--from-profile",
            "adult1",
            "--patient",
            "pat-0001",
            "--person",
            "Robin",
        ]);
    let t = e.tools();
    assert_conforms(&t);
    let all = |args: Value| {
        let mut items = Vec::new();
        let mut args = args;
        loop {
            let r = call(&t, RECORDS, args.clone());
            let v = assert_fits(&t, RECORDS, &r);
            items.extend(v["items"].as_array().unwrap().iter().cloned());
            match v["next_cursor"].as_str() {
                Some(c) => args["cursor"] = c.into(),
                None => return (items, v.clone()),
            }
        }
    };
    let (items, last) = all(json!({"kind": "wearables", "person": "Robin"}));
    assert_eq!(items.len(), 26, "{items:?}");
    // The days it covers: the 31 ending on the newest with data.
    let said = last.to_string();
    assert!(
        said.contains("2026-02-01 to 2026-03-03: the 31 days ending on the newest day"),
        "{said}"
    );
    assert!(items.iter().all(|i| i["kind"] == "wearable"));
    let weight: Vec<&Value> = items
        .iter()
        .filter(|i| i["fields"]["type"] == "weight")
        .collect();
    assert_eq!(weight.len(), 2);
    assert!(weight
        .iter()
        .all(|w| w["detail"].as_str().unwrap().ends_with("kg")));
    let sleep: Vec<&Value> = items
        .iter()
        .filter(|i| i["fields"]["type"] == "sleep")
        .collect();
    assert_eq!(sleep.len(), 3);
    assert!(sleep.iter().all(|s| s["end"].is_string()));
    let (steps, _) = all(
        json!({"kind": "wearables", "person": "Robin", "name": "steps",
                               "since": "2026-03-02"}),
    );
    assert_eq!(steps.len(), 1, "{steps:?}");
    for bad in [
        json!({"kind": "wearables"}),
        json!({"kind": "wearables", "person": "Robin", "active": true}),
        json!({"kind": "wearables", "person": "Nobody"}),
    ] {
        assert!(call(&t, RECORDS, bad.clone()).is_error(), "{bad}");
    }
    // The other answers say nothing of them.
    for (tool, args) in [
        (SUMMARY, json!({"person": "Robin"})),
        (SEARCH, json!({"query": "sleep"})),
        (SEARCH, json!({"query": "steps", "person": "Robin"})),
        (RECORDS, json!({"kind": "results", "person": "Robin"})),
        (RECORDS, json!({"kind": "tests", "person": "Robin"})),
        (RECORDS, json!({"kind": "timeline", "person": "Robin"})),
        (RECORDS, json!({"kind": "changes", "person": "Robin"})),
    ] {
        let r = call(&t, tool, args.clone());
        let text = r.text();
        assert!(
            !text.contains("Sleep duration") && !text.contains("wearable"),
            "{tool} {args}: {text}"
        );
    }
    let _ = std::fs::remove_dir_all(&e.root);
}

/// The harness's profile, `home`, unless the args name one: no variable
/// names a profile any more, so every run passes `--profile`.
fn with_profile<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let named = args
        .iter()
        .any(|a| *a == "--profile" || a.starts_with("--profile="));
    let mut all = if named {
        vec![]
    } else {
        vec!["--profile", "home"]
    };
    all.extend_from_slice(args);
    all
}

/// A payment plan is a dry run until `--write`, is paid by the card charges
/// `bills cards` keeps long after the visit, is said to be a plan and not
/// past due, has its missed month called once the cards were read past it,
/// and is dropped by `bills undo`.
#[test]
fn a_payment_plan_is_recorded_paid_by_its_charges_missed_and_undone() {
    let e = Env::new("payment-plan");
    let dir = fixture_household(&e, "errors", ERRORS);
    let marks = || {
        let text = std::fs::read_to_string(dir.join("marks.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let row = |v: &Value| {
        let mut items = v["items"].as_array().unwrap().iter();
        items.find(|i| i["id"] == EYE_BILL).unwrap().clone()
    };
    let mut plan = vec![
        "bills",
        "plan",
        EYE_BILL,
        "--amount",
        "10.00",
        "--payments",
        "3",
        "--first",
        "2024-08-15",
        "--card-last4",
        "0000",
    ];
    let dry = e.ok(&plan);
    assert_eq!(
        (&dry["status"], &dry["written"]),
        (&json!("would record"), &json!(false))
    );
    assert_eq!(dry["plan"]["total"], "30.00", "{dry}");
    assert!(marks().get("plans").is_none());
    for (also, code) in [(EYE_BILL, 2), ("d_nosuchbillaaaaaaaaaa", 4), ("x", 2)] {
        let out = e.run(&[&plan[..], &["--also", also]].concat());
        assert_eq!(out.status.code(), Some(code), "--also {also}");
    }
    plan.push("--write");
    let id = e.ok(&plan)["id"].as_str().unwrap().to_string();
    assert_eq!(e.ok(&plan)["status"], "unchanged");
    let other = plan.iter().map(|a| if *a == "10.00" { "11.00" } else { a });
    let out = e.run(&other.collect::<Vec<_>>());
    assert_eq!(out.status.code(), Some(2), "another plan on the bill");
    assert_eq!(marks()["plans"].as_array().unwrap().len(), 1);

    // August's and October's charges, of a shop no visit is near by then.
    let tx = |id: &str, day: &str| {
        json!({"id": id, "date": day, "description": "SAMPLE EYE ROOM", "merchant": "Sample Eye Room",
               "amount": 10.0, "currency": "USD", "kind": "charge", "card": "Example card",
               "last4": "0000", "source": "statement", "pending": false})
    };
    let page = json!({"ok": true, "data": {
        "schema": "huishouden.spending_transactions/1", "from": "2024-08-01", "to": "2024-09-30",
        "complete": true, "next": null,
        "transactions": [tx("tx-one", "2024-08-16"), tx("tx-three", "2024-10-14")]}});
    let mut whole = page.clone();
    whole["data"]["to"] = json!("2024-10-31");
    let file = e.records().parent().unwrap().join("plan-cards.json");
    std::fs::write(&file, whole.to_string()).unwrap();
    let cards = [
        "bills",
        "cards",
        "--person",
        "Alex",
        "--since",
        "2024-08-01",
        "--transactions",
        file.to_str().unwrap(),
        "--write",
    ];
    let v = e.ok(&cards);
    assert_eq!(v["people"][0]["plan"], 2, "{v}");
    assert_eq!(
        marks()["plans"][0]["checked"],
        json!(["2024-09-15"]),
        "read whole, with no charge"
    );
    assert_eq!(e.ok(&cards)["people"][0]["written"], false);

    let v = e.ok(&["bills", "list", "--person", "Alex"]);
    let says = "on a payment plan: 2 of 3 paid, 10.00 USD left, missed: about 2024-09-15";
    assert_eq!(row(&v)["plan"]["says"], says);
    let calls = v["worth_a_call"].as_array().unwrap();
    let of_bill: Vec<&Value> = calls.iter().filter(|c| c["bill"] == EYE_BILL).collect();
    assert_eq!(of_bill.len(), 1, "{v}");
    assert_eq!(of_bill[0]["reason"], "plan_missed");

    let t = e.tools();
    let r = call(&t, RECORDS, json!({"kind": "bills", "person": "Alex"}));
    let v = assert_fits(&t, RECORDS, &r);
    let said = row(v)["detail"].as_str().unwrap().to_string();
    assert!(said.contains(says), "{said}");
    assert!(!v.to_string().contains("0000"), "{v}");

    // The household's word pays the month; every one paid settles the bill.
    e.ok(&[
        "bills",
        "paid",
        EYE_BILL,
        "--on",
        "2024-09-15",
        "--amount",
        "10.00",
    ]);
    let v = e.ok(&["bills", "plans", "--person", "Alex"]);
    assert_eq!(v["items"][0]["says"], "payment plan paid in full", "{v}");
    assert_eq!(v["items"][0]["applied"], true);
    assert_eq!(
        row(&e.ok(&["bills", "list", "--person", "Alex"]))["settled"],
        true
    );

    e.ok(&["bills", "undo", &id]);
    assert!(marks().get("plans").is_none());
    let v = e.ok(&["bills", "list", "--person", "Alex"]);
    assert!(row(&v).get("plan").is_none());
}
