//! C-CDA documents read into FHIR R4 resources. A health record a portal
//! gives as a C-CDA (HL7 CDA R2 with the C-CDA R2.1 templates) carries its
//! problems, medications, allergies, results, vital signs, immunizations,
//! encounters and procedures as coded entries. Each entry of those sections
//! becomes the FHIR resource a FHIR source would give for it, so it is
//! filed, merged and shown as one: a record of the same person, code and
//! date from a FHIR source is the same record.
//!
//! A section is known by its template id or, failing that, its LOINC code.
//! Nothing is read from a section's narrative but the words an entry points
//! at, and an entry that says what is not so (`negationInd`) gives no record
//! of a problem or an allergy.

use std::collections::HashMap;

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::{json, Map, Value};

use crate::hash;

/// The extension on a resource read from a C-CDA: the LOINC code of the
/// section it was read from. Nothing of the document's own rendering is in
/// the resource, so a later rendering of it gives the same resource.
pub const FROM: &str = "https://own-your-health.github.io/medrec/fhir/ccda-section";

/// How deep elements may nest.
const DEPTH: usize = 128;
/// How many elements a document may have.
const MOST: usize = 2_000_000;

/// One element: its local name, its attributes by local name, its text (its
/// own, not its elements'), the elements in it, and its text and elements in
/// the document's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Node>,
    order: Vec<Piece>,
}

/// One piece of an element's content: a run of its text, or the element at
/// an index of its `children`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Child(usize),
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        let a = self.attrs.iter().find(|(k, _)| k == name);
        a.map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// The element at `path` (names joined by `/`).
    pub fn at(&self, path: &str) -> Option<&Node> {
        path.split('/').try_fold(self, |n, name| n.child(name))
    }

    fn push(&mut self, n: Node) {
        self.order.push(Piece::Child(self.children.len()));
        self.children.push(n);
    }

    /// One run of text is one piece, however the document escaped it.
    fn push_text(&mut self, t: &str) {
        self.text.push_str(t);
        match self.order.last_mut() {
            Some(Piece::Text(run)) => run.push_str(t),
            _ => self.order.push(Piece::Text(t.to_string())),
        }
    }

    fn has_template(&self, root: &str) -> bool {
        self.all("templateId").any(|t| t.attr("root") == Some(root))
    }

    fn null(&self) -> bool {
        self.attr("nullFlavor").is_some()
    }

    /// Its text and that of every element in it, in the document's order,
    /// its spaces made one. An element in a line (`content`, `sub`, `sup`)
    /// joins the words around it; any other (`br`, a cell) parts them.
    pub fn words(&self) -> String {
        fn walk(n: &Node, out: &mut String) {
            let inline = matches!(n.name.as_str(), "content" | "sub" | "sup" | "linkHtml");
            if !inline {
                out.push(' ');
            }
            for p in &n.order {
                match p {
                    Piece::Text(t) => out.push_str(t),
                    Piece::Child(i) => walk(&n.children[*i], out),
                }
            }
            if !inline {
                out.push(' ');
            }
        }
        let mut s = String::new();
        walk(self, &mut s);
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or_default().to_string()
}

fn element(e: &BytesStart) -> Node {
    let attrs = e
        .attributes()
        .flatten()
        .map(|a| {
            let v = a
                // A declared entity stands for nothing, as in text.
                .normalized_value_with(XmlVersion::Implicit1_0, 1, |e| {
                    resolve_predefined_entity(e).or(Some(""))
                })
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| a.value.to_string());
            (local(a.key.as_ref()), v)
        })
        .collect();
    Node {
        name: local(e.name().as_ref()),
        attrs,
        ..Node::default()
    }
}

/// A document's text: UTF-8 as most are, and each byte that is not UTF-8 as
/// the character of that number, which is ISO-8859-1 and nearly
/// Windows-1252, the encodings older systems write. A stray byte costs only
/// its own character, not the document's others.
fn as_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.into();
    }
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(chunk.invalid().iter().map(|&b| b as char));
    }
    out.into()
}

/// What a reference in text stands for: a character, or one of XML's own
/// five entities. Any other entity, one a document declares, stands for
/// nothing.
fn reference(r: &BytesRef) -> String {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return c.to_string();
    }
    let name = r.xml10_content();
    resolve_predefined_entity(&name)
        .unwrap_or_default()
        .to_string()
}

/// The root element of `bytes`, when they are well formed XML. No entity a
/// document declares is read: quick-xml expands only XML's own.
pub fn parse(bytes: &[u8]) -> Option<Node> {
    let text = as_text(bytes);
    let mut reader = Reader::from_str(&text);
    let mut stack: Vec<Node> = Vec::new();
    let mut count = 0usize;
    loop {
        let event = reader.read_event().ok()?;
        match event {
            Event::Start(e) => {
                count += 1;
                if stack.len() >= DEPTH || count > MOST {
                    return None;
                }
                stack.push(element(&e));
            }
            Event::Empty(e) => {
                count += 1;
                if count > MOST {
                    return None;
                }
                let n = element(&e);
                match stack.last_mut() {
                    Some(p) => p.push(n),
                    None => return Some(n),
                }
            }
            Event::End(_) => {
                let n = stack.pop()?;
                match stack.last_mut() {
                    Some(p) => p.push(n),
                    None => return Some(n),
                }
            }
            Event::Text(t) => {
                if let Some(p) = stack.last_mut() {
                    p.push_text(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(p) = stack.last_mut() {
                    p.push_text(&reference(&r));
                }
            }
            Event::CData(t) => {
                if let Some(p) = stack.last_mut() {
                    p.push_text(&t.xml10_content());
                }
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// Whether `bytes` are a CDA document.
pub fn is_ccda(bytes: &[u8]) -> bool {
    head_is_cda(bytes) && parse(bytes).is_some_and(|n| n.name == "ClinicalDocument")
}

/// A cheap look before a parse: the first element is a ClinicalDocument.
fn head_is_cda(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    String::from_utf8_lossy(head).contains("ClinicalDocument")
}

/// The sections read: each by its template id (with or without entries
/// required: `.1` added) and its LOINC code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Problems,
    Medications,
    Allergies,
    Results,
    Vitals,
    Immunizations,
    Encounters,
    Procedures,
}

/// The C-CDA sections medrec reads, by template and by LOINC code, each with
/// the code's LOINC long common name beside it, as LOINC's license asks of
/// software that carries its codes. The names are from NLM's Clinical Table
/// Search Service (`clinicaltables.nlm.nih.gov/api/loinc_items/v3`,
/// `LONG_COMMON_NAME`), read 2026-11-29. Nothing matches by these names.
const SECTIONS: &[(&str, &str, &str, Kind)] = &[
    (
        "2.16.840.1.113883.10.20.22.2.5",
        "11450-4",
        "Problem list - Reported",
        Kind::Problems,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.1",
        "10160-0",
        "History of Medication use Narrative",
        Kind::Medications,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.6",
        "48765-2",
        "Allergies and adverse reactions Document",
        Kind::Allergies,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.3",
        "30954-2",
        "Relevant diagnostic tests/laboratory data note",
        Kind::Results,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.4",
        "8716-3",
        "Vital signs note",
        Kind::Vitals,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.2",
        "11369-6",
        "History of Immunization note",
        Kind::Immunizations,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.22",
        "46240-8",
        "History of Hospitalizations+Outpatient visits Narrative",
        Kind::Encounters,
    ),
    (
        "2.16.840.1.113883.10.20.22.2.7",
        "47519-4",
        "History of Procedures Document",
        Kind::Procedures,
    ),
];

const LOINC_OID: &str = "2.16.840.1.113883.6.1";

fn section_kind(s: &Node) -> Option<(Kind, &'static str)> {
    let by_template = SECTIONS.iter().find(|(root, _, _, _)| {
        s.all("templateId").any(|t| {
            let r = t.attr("root").unwrap_or("");
            r == *root || r.strip_prefix(*root) == Some(".1")
        })
    });
    let by_code = || {
        let c = s.child("code")?;
        if c.attr("codeSystem") != Some(LOINC_OID) {
            return None;
        }
        let code = c.attr("code")?;
        SECTIONS.iter().find(|(_, loinc, _, _)| *loinc == code)
    };
    by_template
        .or_else(by_code)
        .map(|(_, loinc, _, k)| (*k, *loinc))
}

/// Every section of the document's body, those inside sections too.
fn sections(doc: &Node) -> Vec<&Node> {
    fn walk<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
        for c in n.all("component") {
            if let Some(s) = c.child("section") {
                out.push(s);
                walk(s, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(body) = doc.at("component/structuredBody") {
        walk(body, &mut out);
    }
    out
}

/// The FHIR system of a code system's OID.
fn system(oid: &str) -> String {
    match oid {
        LOINC_OID => crate::normalize::LOINC.into(),
        "2.16.840.1.113883.6.96" => crate::normalize::SNOMED.into(),
        "2.16.840.1.113883.6.88" => crate::normalize::RXNORM.into(),
        "2.16.840.1.113883.6.90" => crate::normalize::ICD10.into(),
        "2.16.840.1.113883.6.103" => "http://hl7.org/fhir/sid/icd-9-cm".into(),
        "2.16.840.1.113883.6.12" => "http://www.ama-assn.org/go/cpt".into(),
        "2.16.840.1.113883.12.292" => crate::normalize::CVX.into(),
        "2.16.840.1.113883.6.69" => "http://hl7.org/fhir/sid/ndc".into(),
        "2.16.840.1.113883.6.4" => "http://www.cms.gov/Medicare/Coding/ICD10".into(),
        "2.16.840.1.113883.6.285" => "urn:oid:2.16.840.1.113883.6.285".into(),
        "2.16.840.1.113883.5.83" => {
            "http://terminology.hl7.org/CodeSystem/v3-ObservationInterpretation".into()
        }
        "2.16.840.1.113883.5.4" => "http://terminology.hl7.org/CodeSystem/v3-ActCode".into(),
        "2.16.840.1.113883.5.8" => "http://terminology.hl7.org/CodeSystem/v3-ActReason".into(),
        other => format!("urn:oid:{other}"),
    }
}

/// What one document gives: its narrative's words by `ID`, to read what an
/// entry points at.
struct Doc<'a> {
    by_id: HashMap<&'a str, &'a Node>,
}

impl<'a> Doc<'a> {
    fn new(root: &'a Node) -> Doc<'a> {
        fn walk<'a>(n: &'a Node, out: &mut HashMap<&'a str, &'a Node>) {
            if let Some(id) = n.attr("ID") {
                out.insert(id, n);
            }
            for c in &n.children {
                walk(c, out);
            }
        }
        let mut by_id = HashMap::new();
        walk(root, &mut by_id);
        Doc { by_id }
    }

    /// The words of `n`: its own, or those of the narrative its
    /// `reference` points at.
    fn text_of(&self, n: &Node) -> Option<String> {
        if let Some(r) = n.child("reference").and_then(|r| r.attr("value")) {
            let id = r.strip_prefix('#').unwrap_or(r);
            if let Some(t) = self.by_id.get(id) {
                return Some(t.words()).filter(|w| !w.is_empty());
            }
        }
        Some(n.words()).filter(|w| !w.is_empty())
    }

    /// A CD as a CodeableConcept: the code and its translations, and the
    /// words its original text points at.
    fn concept(&self, c: &Node) -> Option<Value> {
        let mut codings = Vec::new();
        let mut push = |n: &Node| {
            if let (Some(code), Some(oid)) = (n.attr("code"), n.attr("codeSystem")) {
                let mut m = Map::new();
                m.insert("system".into(), json!(system(oid)));
                m.insert("code".into(), json!(code));
                if let Some(d) = n.attr("displayName").filter(|d| !d.trim().is_empty()) {
                    m.insert("display".into(), json!(d.trim()));
                }
                codings.push(Value::Object(m));
            }
        };
        push(c);
        for t in c.all("translation") {
            push(t);
        }
        let text = c
            .child("originalText")
            .and_then(|o| self.text_of(o))
            .or_else(|| c.attr("displayName").map(str::to_string));
        let mut m = Map::new();
        if !codings.is_empty() {
            m.insert("coding".into(), Value::Array(codings));
        }
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            m.insert("text".into(), json!(t.trim()));
        }
        (!m.is_empty()).then_some(Value::Object(m))
    }
}

/// An HL7 time stamp as a FHIR date or dateTime. A time with no zone is
/// given as its day alone: FHIR needs a zone with a time.
pub fn ts(v: &str) -> Option<String> {
    let v = v.trim();
    let (body, zone) = match v.find(['+', '-']) {
        Some(i) => (&v[..i], Some(&v[i..])),
        None => (v, None),
    };
    let body = body.split('.').next().unwrap_or("");
    if !body.bytes().all(|b| b.is_ascii_digit()) || body.len() < 4 {
        return None;
    }
    let part = |a: usize, b: usize| body.get(a..b);
    let date = match body.len() {
        4 | 5 => return Some(body[..4].into()),
        6 | 7 => return Some(format!("{}-{}", &body[..4], &body[4..6])),
        _ => format!("{}-{}-{}", &body[..4], part(4, 6)?, part(6, 8)?),
    };
    let zone = match zone {
        Some(z) if z.len() == 5 && z[1..].bytes().all(|b| b.is_ascii_digit()) => {
            format!("{}:{}", &z[..3], &z[3..])
        }
        _ => return Some(date),
    };
    if body.len() < 10 {
        return Some(date);
    }
    let hh = part(8, 10)?;
    let mm = part(10, 12).unwrap_or("00");
    let ss = part(12, 14).unwrap_or("00");
    Some(format!("{date}T{hh}:{mm}:{ss}{zone}"))
}

/// An effectiveTime's point, start and end.
fn times(n: Option<&Node>) -> (Option<String>, Option<String>, Option<String>) {
    let Some(n) = n else {
        return (None, None, None);
    };
    let of = |m: Option<&Node>| {
        m.filter(|m| !m.null())
            .and_then(|m| m.attr("value"))
            .and_then(ts)
    };
    (of(Some(n)), of(n.child("low")), of(n.child("high")))
}

/// The first effectiveTime that is a time or an interval (a medication's
/// frequency is a second one, a PIVL_TS).
fn effective(n: &Node) -> Option<&Node> {
    n.all("effectiveTime")
        .find(|e| !matches!(e.attr("type"), Some("PIVL_TS" | "EIVL_TS" | "SXPR_TS")))
}

/// An XML decimal or double as a JSON number, spelled as the document spells
/// it but for what JSON cannot write: a `+`, a bare `.` at either end, and
/// leading zeros.
fn number(s: &str) -> Option<Value> {
    let s = s.trim();
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ("-", &s[1..]),
        Some(b'+') => ("", &s[1..]),
        _ => ("", s),
    };
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (whole, part) = match mantissa.split_once('.') {
        Some((w, p)) => (w, Some(p)),
        None => (mantissa, None),
    };
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole)
        || !part.is_none_or(digits)
        || (whole.is_empty() && part.is_none_or(str::is_empty))
    {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let mut out = format!("{sign}{}", if whole.is_empty() { "0" } else { whole });
    if let Some(p) = part.filter(|p| !p.is_empty()) {
        out.push('.');
        out.push_str(p);
    }
    if let Some(e) = exponent {
        let (es, ed) = match e.as_bytes().first() {
            Some(b'-') => ("-", &e[1..]),
            Some(b'+') => ("", &e[1..]),
            _ => ("", e),
        };
        if ed.is_empty() || !digits(ed) {
            return None;
        }
        out.push_str(&format!("e{es}{ed}"));
    }
    serde_json::from_str(&out).ok()
}

/// A quantity's value that is no number, kept as the document writes it
/// with its unit.
fn as_written(n: &Node) -> Option<Value> {
    let v = n.attr("value").map(str::trim).filter(|v| !v.is_empty())?;
    let unit = n.attr("unit").filter(|u| !u.is_empty() && *u != "1");
    Some(json!(match unit {
        Some(u) => format!("{v} {u}"),
        None => v.to_string(),
    }))
}

fn quantity(n: &Node) -> Option<Value> {
    let mut m = Map::new();
    m.insert("value".into(), number(n.attr("value")?)?);
    if let Some(u) = n.attr("unit").filter(|u| !u.is_empty() && *u != "1") {
        m.insert("unit".into(), json!(u));
        m.insert("system".into(), json!("http://unitsofmeasure.org"));
        m.insert("code".into(), json!(u));
    }
    Some(Value::Object(m))
}

fn range(n: &Node) -> Option<Value> {
    let mut m = Map::new();
    if let Some(q) = n.child("low").and_then(quantity) {
        m.insert("low".into(), q);
    }
    if let Some(q) = n.child("high").and_then(quantity) {
        m.insert("high".into(), q);
    }
    (!m.is_empty()).then_some(Value::Object(m))
}

/// An observation's value as FHIR's `value[x]`.
fn value(doc: &Doc, obs: &Node) -> Option<(&'static str, Value)> {
    let v = obs.child("value").filter(|v| !v.null())?;
    let ty = v.attr("type").unwrap_or("");
    let text = || Some(v.words()).filter(|w| !w.is_empty());
    // A number that is none is kept as the document writes it.
    let written = || Some(("valueString", as_written(v)?));
    Some(match ty {
        "PQ" => match quantity(v) {
            Some(q) => ("valueQuantity", q),
            None => return written(),
        },
        "REAL" => match number(v.attr("value")?) {
            Some(n) => ("valueQuantity", json!({"value": n})),
            None => return written(),
        },
        "INT" => match number(v.attr("value")?).filter(Value::is_i64) {
            Some(n) => ("valueInteger", n),
            None => return written(),
        },
        "IVL_PQ" => ("valueRange", range(v)?),
        "BL" => ("valueBoolean", json!(v.attr("value")? == "true")),
        "TS" => ("valueDateTime", json!(ts(v.attr("value")?)?)),
        "CD" | "CE" | "CO" | "CV" => ("valueCodeableConcept", doc.concept(v)?),
        _ => (
            "valueString",
            json!(text().or_else(|| v.attr("value").map(str::to_string))?),
        ),
    })
}

fn name_of(n: &Node) -> Option<String> {
    let name = n.child("name")?;
    let mut parts: Vec<String> = name
        .all("given")
        .chain(name.all("family"))
        .map(Node::words)
        .filter(|w| !w.is_empty())
        .collect();
    if parts.is_empty() {
        parts.push(name.words());
    }
    let mut s = parts.join(" ");
    if let Some(suffix) = name
        .child("suffix")
        .map(Node::words)
        .filter(|w| !w.is_empty())
    {
        s = format!("{s}, {suffix}");
    }
    Some(s).filter(|s| !s.is_empty())
}

/// Who performed an entry: a person's name, else their organization's.
fn performer(n: &Node) -> Option<String> {
    let e = n.child("performer")?.child("assignedEntity")?;
    e.child("assignedPerson")
        .and_then(name_of)
        .or_else(|| e.child("representedOrganization").and_then(name_of))
}

/// Where an entry took place: a LOC participant's place.
fn place(n: &Node) -> Option<String> {
    let p = n
        .all("participant")
        .find(|p| p.attr("typeCode") == Some("LOC"))?;
    let role = p.child("participantRole")?;
    role.child("playingEntity").and_then(name_of)
}

fn coded(system: &str, code: &str) -> Value {
    json!({"coding": [{"system": system, "code": code}]})
}

/// The entry's own key: its first id with what it says (its code, time,
/// value and what it gives, with the words its original text points at),
/// so two entries that share an id are two, and one a later rendering of
/// the document gives again, under another Binary, is the same.
fn entry_key(doc: &Doc, n: &Node) -> String {
    let id = n.all("id").find(|i| !i.null()).map(|i| {
        format!(
            "{}|{}",
            i.attr("root").unwrap_or(""),
            i.attr("extension").unwrap_or("")
        )
    });
    let mut says = String::new();
    for k in [
        "code",
        "value",
        "effectiveTime",
        "consumable",
        "participant",
    ] {
        for c in n.all(k) {
            canon(doc, c, &mut says);
        }
    }
    format!("{}|{says}", id.unwrap_or_default())
}

/// Text as a JSON string: quoted the same way in every build, unlike `Debug`,
/// since the ids it goes into name files.
fn quoted(t: &str) -> String {
    Value::from(t).to_string()
}

/// An element as what it says: its name, its attributes in order of name,
/// its words and its elements, without the spaces between them. An original
/// text is the words it points at, not where they are, which a rendering
/// lays out and numbers as it likes.
fn canon(doc: &Doc, n: &Node, out: &mut String) {
    if n.name == "originalText" {
        let words = doc.text_of(n).unwrap_or_default();
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        out.push_str(&format!("<originalText>{}</>", quoted(&words)));
        return;
    }
    if matches!(n.name.as_str(), "text" | "reference") {
        return;
    }
    out.push('<');
    out.push_str(&n.name);
    let mut attrs: Vec<&(String, String)> = n.attrs.iter().collect();
    attrs.sort();
    for (k, v) in attrs {
        out.push_str(&format!(" {k}={}", quoted(v)));
    }
    out.push('>');
    for p in &n.order {
        match p {
            Piece::Text(t) => {
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !t.is_empty() {
                    out.push_str(&quoted(&t));
                }
            }
            Piece::Child(i) => canon(doc, &n.children[*i], out),
        }
    }
    out.push_str("</>");
}

/// What every resource read from one document carries.
struct Base<'a> {
    patient: &'a str,
    doc: &'a Doc<'a>,
}

impl Base<'_> {
    fn resource(&self, ty: &str, loinc: &str, entry: &Node, mut body: Map<String, Value>) -> Value {
        // A result's time can be its panel's, which the entry does not hold.
        // As JSON text, which is the same from one build to the next.
        let when = ["effectiveDateTime", "effectivePeriod"]
            .map(|k| body.get(k).map(Value::to_string).unwrap_or_default())
            .join("|");
        let key = format!(
            "{}|{loinc}|{ty}|{}|{when}",
            self.patient,
            entry_key(self.doc, entry)
        );
        let id = format!("ccda-{}", &hash::sha256_hex(key.as_bytes())[..32]);
        let mut m = Map::new();
        m.insert("resourceType".into(), json!(ty));
        m.insert("id".into(), json!(id));
        m.insert(
            "extension".into(),
            json!([{"url": FROM, "valueString": loinc}]),
        );
        let who = json!({"reference": format!("Patient/{}", self.patient)});
        let field = match ty {
            "AllergyIntolerance" | "Immunization" => "patient",
            _ => "subject",
        };
        m.insert(field.into(), who);
        m.append(&mut body);
        Value::Object(m)
    }
}

fn status_of(n: &Node) -> Option<&str> {
    n.child("statusCode").and_then(|s| s.attr("code"))
}

fn negated(n: &Node) -> bool {
    n.attr("negationInd") == Some("true")
}

/// Whether an entry tells of what happened (`moodCode` EVN, CDA's default),
/// not of what is planned, asked for or intended.
fn happened(n: &Node) -> bool {
    n.attr("moodCode").is_none_or(|m| m == "EVN")
}

fn put(m: &mut Map<String, Value>, k: &str, v: Option<Value>) {
    if let Some(v) = v {
        m.insert(k.into(), v);
    }
}

fn put_str(m: &mut Map<String, Value>, k: &str, v: Option<String>) {
    put(m, k, v.map(Value::from));
}

/// The observations in an entry's relationships with a template.
fn related<'a>(n: &'a Node, template: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
    n.all("entryRelationship")
        .filter_map(|r| r.child("observation"))
        .filter(move |o| o.has_template(template))
}

fn problem(doc: &Doc, base: &Base, loinc: &str, act: &Node, obs: &Node) -> Option<Value> {
    if negated(obs) {
        return None;
    }
    let code = obs
        .child("value")
        .filter(|v| !v.null())
        .and_then(|v| doc.concept(v))?;
    let (_, onset, abated) = times(effective(obs));
    let (_, recorded, _) = times(effective(act));
    // The problem's own status observation, else its concern's status.
    let stated =
        related(obs, "2.16.840.1.113883.10.20.22.4.6").find_map(|s| s.child("value")?.attr("code"));
    let clinical = match (stated, status_of(act)) {
        (Some("55561003"), _) => "active",    // SNOMED CT
        (Some("73425007"), _) => "inactive",  // SNOMED CT
        (Some("413322009"), _) => "resolved", // SNOMED CT
        (_, Some("active")) => "active",
        (_, Some("completed")) if abated.is_some() => "resolved",
        (_, Some("completed" | "suspended" | "aborted")) => "inactive",
        _ => "active",
    };
    let mut m = Map::new();
    m.insert(
        "clinicalStatus".into(),
        coded(
            "http://terminology.hl7.org/CodeSystem/condition-clinical",
            clinical,
        ),
    );
    m.insert(
        "category".into(),
        json!([coded(
            "http://terminology.hl7.org/CodeSystem/condition-category",
            "problem-list-item"
        )]),
    );
    m.insert("code".into(), code);
    put_str(&mut m, "onsetDateTime", onset);
    put_str(&mut m, "abatementDateTime", abated);
    put_str(&mut m, "recordedDate", recorded);
    Some(base.resource("Condition", loinc, obs, m))
}

fn medication(doc: &Doc, base: &Base, loinc: &str, sa: &Node) -> Option<Value> {
    // No known medicines, or a medicine not taken: no medicine.
    if negated(sa) {
        return None;
    }
    let material = sa.at("consumable/manufacturedProduct/manufacturedMaterial")?;
    let concept = material
        .child("code")
        .and_then(|c| doc.concept(c))
        .or_else(|| {
            let name = material.child("name").map(Node::words)?;
            (!name.is_empty()).then(|| json!({"text": name}))
        })?;
    let status = match status_of(sa) {
        Some("active") => "active",
        Some("completed") => "completed",
        Some("aborted" | "cancelled") => "stopped",
        Some("suspended" | "held") => "on-hold",
        _ => "unknown",
    };
    let (point, start, end) = times(effective(sa));
    let mut m = Map::new();
    m.insert("status".into(), json!(status));
    m.insert("medicationCodeableConcept".into(), concept);
    let mut period = Map::new();
    put_str(&mut period, "start", start.or(point));
    put_str(&mut period, "end", end);
    if !period.is_empty() {
        m.insert("effectivePeriod".into(), Value::Object(period));
    }
    // The sig: the instructions' words, else the entry's.
    let sig = sa
        .all("entryRelationship")
        .filter_map(|r| r.child("substanceAdministration"))
        .find(|s| s.has_template("2.16.840.1.113883.10.20.22.4.147"))
        .and_then(|s| s.child("text"))
        .or_else(|| sa.child("text"))
        .and_then(|t| doc.text_of(t));
    if let Some(sig) = sig {
        m.insert("dosage".into(), json!([{"text": sig}]));
    }
    Some(base.resource("MedicationStatement", loinc, sa, m))
}

fn allergy(doc: &Doc, base: &Base, loinc: &str, act: &Node, obs: &Node) -> Option<Value> {
    if negated(obs) {
        return None;
    }
    let substance = obs
        .all("participant")
        .find_map(|p| p.at("participantRole/playingEntity/code"))
        .filter(|c| !c.null() || c.child("originalText").is_some())
        .and_then(|c| doc.concept(c))
        .or_else(|| obs.child("value").and_then(|v| doc.concept(v)))?;
    let clinical = match status_of(act) {
        Some("completed") => "resolved",
        Some("suspended" | "aborted") => "inactive",
        _ => "active",
    };
    let (_, onset, _) = times(effective(obs));
    let mut m = Map::new();
    m.insert(
        "clinicalStatus".into(),
        coded(
            "http://terminology.hl7.org/CodeSystem/allergyintolerance-clinical",
            clinical,
        ),
    );
    m.insert("code".into(), substance);
    put_str(&mut m, "onsetDateTime", onset);
    let criticality = related(obs, "2.16.840.1.113883.10.20.22.4.145")
        .find_map(|c| c.child("value")?.attr("code"))
        .and_then(|c| match c {
            "CRITL" => Some("low"),
            "CRITH" => Some("high"),
            "CRITU" => Some("unable-to-assess"),
            _ => None,
        });
    put(&mut m, "criticality", criticality.map(Value::from));
    let reactions: Vec<Value> = related(obs, "2.16.840.1.113883.10.20.22.4.9")
        .filter(|r| !negated(r))
        .filter_map(|r| r.child("value").and_then(|v| doc.concept(v)))
        .map(|c| json!({"manifestation": [c]}))
        .collect();
    if !reactions.is_empty() {
        m.insert("reaction".into(), Value::Array(reactions));
    }
    Some(base.resource("AllergyIntolerance", loinc, obs, m))
}

fn observation(
    doc: &Doc,
    base: &Base,
    loinc: &str,
    obs: &Node,
    category: &str,
    when: Option<String>,
) -> Option<Value> {
    if negated(obs) {
        return None;
    }
    let code = obs
        .child("code")
        .filter(|c| !c.null() || c.child("originalText").is_some());
    let code = code.and_then(|c| doc.concept(c))?;
    let status = match status_of(obs) {
        Some("completed") | None => "final",
        Some("active") => "preliminary",
        Some("aborted" | "cancelled") => "cancelled",
        Some(_) => "unknown",
    };
    let (point, start, _) = times(effective(obs));
    let mut m = Map::new();
    m.insert("status".into(), json!(status));
    m.insert(
        "category".into(),
        json!([coded(
            "http://terminology.hl7.org/CodeSystem/observation-category",
            category
        )]),
    );
    m.insert("code".into(), code);
    put_str(&mut m, "effectiveDateTime", point.or(start).or(when));
    if let Some((k, v)) = value(doc, obs) {
        m.insert(k.into(), v);
    }
    let interpretation: Vec<Value> = obs
        .all("interpretationCode")
        .filter(|c| !c.null())
        .filter_map(|c| doc.concept(c))
        .collect();
    if !interpretation.is_empty() {
        m.insert("interpretation".into(), Value::Array(interpretation));
    }
    let ranges: Vec<Value> = obs
        .all("referenceRange")
        .filter_map(|r| r.child("observationRange"))
        .filter_map(|r| {
            let mut m = Map::new();
            if let Some(v) = r
                .child("value")
                .filter(|v| v.attr("type") == Some("IVL_PQ"))
            {
                if let Some(Value::Object(mut q)) = range(v) {
                    m.append(&mut q);
                }
            }
            let text = r.child("text").and_then(|t| doc.text_of(t)).or_else(|| {
                let v = r.child("value")?;
                (v.attr("type") != Some("IVL_PQ"))
                    .then(|| v.words())
                    .filter(|w| !w.is_empty())
            });
            put_str(&mut m, "text", text);
            (!m.is_empty()).then_some(Value::Object(m))
        })
        .collect();
    if !ranges.is_empty() {
        m.insert("referenceRange".into(), Value::Array(ranges));
    }
    if let Some(who) = obs.child("performer").and_then(|_| performer(obs)) {
        m.insert("performer".into(), json!([{"display": who}]));
    }
    Some(base.resource("Observation", loinc, obs, m))
}

fn immunization(doc: &Doc, base: &Base, loinc: &str, sa: &Node) -> Option<Value> {
    if !happened(sa) {
        return None;
    }
    let material = sa.at("consumable/manufacturedProduct/manufacturedMaterial")?;
    let vaccine = material.child("code").and_then(|c| doc.concept(c))?;
    let status = match (negated(sa), status_of(sa)) {
        (true, _) | (_, Some("aborted" | "cancelled")) => "not-done",
        _ => "completed",
    };
    let (point, start, _) = times(effective(sa));
    let mut m = Map::new();
    m.insert("status".into(), json!(status));
    m.insert("vaccineCode".into(), vaccine);
    put_str(&mut m, "occurrenceDateTime", point.or(start));
    let lot = material.child("lotNumberText").map(Node::words);
    put_str(&mut m, "lotNumber", lot.filter(|l| !l.is_empty()));
    if status == "not-done" {
        let reason = related(sa, "2.16.840.1.113883.10.20.22.4.53")
            .find_map(|o| o.child("code").and_then(|c| doc.concept(c)));
        put(&mut m, "statusReason", reason);
    }
    if let Some(who) = performer(sa) {
        m.insert("performer".into(), json!([{"actor": {"display": who}}]));
    }
    Some(base.resource("Immunization", loinc, sa, m))
}

fn encounter(doc: &Doc, base: &Base, loinc: &str, enc: &Node) -> Option<Value> {
    if !happened(enc) {
        return None;
    }
    let ty = enc.child("code").and_then(|c| doc.concept(c));
    let (point, start, end) = times(effective(enc));
    let start = start.or(point);
    if ty.is_none() && start.is_none() {
        return None;
    }
    let mut m = Map::new();
    m.insert(
        "status".into(),
        json!(if start.is_some() {
            "finished"
        } else {
            "unknown"
        }),
    );
    put(&mut m, "type", ty.map(|t| json!([t])));
    let mut period = Map::new();
    put_str(&mut period, "start", start);
    put_str(&mut period, "end", end);
    if !period.is_empty() {
        m.insert("period".into(), Value::Object(period));
    }
    if let Some(who) = performer(enc) {
        m.insert(
            "participant".into(),
            json!([{"individual": {"display": who}}]),
        );
    }
    if let Some(at) = place(enc) {
        m.insert("location".into(), json!([{"location": {"display": at}}]));
    }
    // Its diagnoses: the problems of its Encounter Diagnosis acts.
    let reasons: Vec<Value> = enc
        .all("entryRelationship")
        .filter_map(|r| r.child("act"))
        .filter(|a| a.has_template("2.16.840.1.113883.10.20.22.4.80"))
        .flat_map(|a| {
            a.all("entryRelationship")
                .filter_map(|r| r.child("observation"))
                .filter(|o| !negated(o))
                .filter_map(|o| o.child("value").and_then(|v| doc.concept(v)))
                .collect::<Vec<_>>()
        })
        .collect();
    if !reasons.is_empty() {
        m.insert("reasonCode".into(), Value::Array(reasons));
    }
    Some(base.resource("Encounter", loinc, enc, m))
}

fn procedure(doc: &Doc, base: &Base, loinc: &str, p: &Node) -> Option<Value> {
    if !happened(p) {
        return None;
    }
    let code = p.child("code").and_then(|c| doc.concept(c))?;
    let status = match (negated(p), status_of(p)) {
        (true, _) => "not-done",
        (_, Some("completed")) => "completed",
        (_, Some("active")) => "in-progress",
        (_, Some("aborted")) => "stopped",
        (_, Some("cancelled")) => "not-done",
        _ => "unknown",
    };
    let (point, start, end) = times(effective(p));
    let mut m = Map::new();
    m.insert("status".into(), json!(status));
    m.insert("code".into(), code);
    match (point, start, end) {
        (Some(at), None, None) => {
            m.insert("performedDateTime".into(), json!(at));
        }
        (point, start, end) => {
            let mut period = Map::new();
            put_str(&mut period, "start", start.or(point));
            put_str(&mut period, "end", end);
            if !period.is_empty() {
                m.insert("performedPeriod".into(), Value::Object(period));
            }
        }
    }
    if let Some(who) = performer(p) {
        m.insert("performer".into(), json!([{"actor": {"display": who}}]));
    }
    if let Some(at) = place(p) {
        m.insert("location".into(), json!({"display": at}));
    }
    Some(base.resource("Procedure", loinc, p, m))
}

/// The FHIR resources a C-CDA's sections give, for the patient the stream
/// names, born on `born` where the stream says. A document that is not a
/// C-CDA gives none, nor one whose patient (`recordTarget`) was born on
/// another day: it is somebody else's.
pub fn resources(patient: &str, born: Option<&str>, bytes: &[u8]) -> Vec<Value> {
    read(patient, born, bytes).1
}

/// The document's own time (its `effectiveTime`), and [`resources`].
pub fn read(patient: &str, born: Option<&str>, bytes: &[u8]) -> (Option<String>, Vec<Value>) {
    if !head_is_cda(bytes) {
        return (None, Vec::new());
    }
    let Some(root) = parse(bytes).filter(|n| n.name == "ClinicalDocument") else {
        return (None, Vec::new());
    };
    if !of_patient(&root, born) {
        return (None, Vec::new());
    }
    let time = root
        .child("effectiveTime")
        .and_then(|t| ts(t.attr("value")?));
    (time, of_sections(&root, patient))
}

fn of_sections(root: &Node, patient: &str) -> Vec<Value> {
    let doc = Doc::new(root);
    let base = Base { patient, doc: &doc };
    let mut out = Vec::new();
    for s in sections(root) {
        let Some((kind, loinc)) = section_kind(s) else {
            continue;
        };
        if s.attr("nullFlavor").is_some() {
            continue;
        }
        for entry in s.all("entry") {
            read_entry(&doc, &base, kind, loinc, entry, &mut out);
        }
    }
    out
}

fn read_entry(doc: &Doc, base: &Base, kind: Kind, loinc: &str, entry: &Node, out: &mut Vec<Value>) {
    let first = |name: &str| entry.child(name);
    match kind {
        Kind::Problems => {
            if let Some(act) = first("act") {
                let problems = act
                    .all("entryRelationship")
                    .filter_map(|r| r.child("observation"));
                out.extend(problems.filter_map(|o| problem(doc, base, loinc, act, o)));
            } else if let Some(o) = first("observation") {
                out.extend(problem(doc, base, loinc, o, o));
            }
        }
        Kind::Allergies => {
            if let Some(act) = first("act") {
                let allergies = related(act, "2.16.840.1.113883.10.20.22.4.7");
                out.extend(allergies.filter_map(|o| allergy(doc, base, loinc, act, o)));
            } else if let Some(o) = first("observation") {
                out.extend(allergy(doc, base, loinc, o, o));
            }
        }
        Kind::Medications => {
            out.extend(
                first("substanceAdministration").and_then(|s| medication(doc, base, loinc, s)),
            );
        }
        Kind::Immunizations => {
            out.extend(
                first("substanceAdministration").and_then(|s| immunization(doc, base, loinc, s)),
            );
        }
        Kind::Results | Kind::Vitals => {
            let category = if kind == Kind::Vitals {
                "vital-signs"
            } else {
                "laboratory"
            };
            if let Some(org) = first("organizer") {
                let (point, start, _) = times(effective(org));
                let when = point.or(start);
                for o in org.all("component").filter_map(|c| c.child("observation")) {
                    out.extend(observation(doc, base, loinc, o, category, when.clone()));
                }
            } else if let Some(o) = first("observation") {
                out.extend(observation(doc, base, loinc, o, category, None));
            }
        }
        Kind::Encounters => {
            out.extend(first("encounter").and_then(|e| encounter(doc, base, loinc, e)));
        }
        Kind::Procedures => {
            let p = first("procedure")
                .or_else(|| first("observation"))
                .or_else(|| first("act"));
            out.extend(p.and_then(|p| procedure(doc, base, loinc, p)));
        }
    }
}

/// Whether a document is of the patient born on `born`: every patient it
/// names (`recordTarget`) with a birth date was born then, to the precision
/// both give (a year, a month or a day).
fn of_patient(root: &Node, born: Option<&str>) -> bool {
    let Some(born) = born.map(|b| b.get(..10).unwrap_or(b)) else {
        return true;
    };
    root.all("recordTarget")
        .filter_map(|t| t.at("patientRole/patient/birthTime"))
        .filter(|b| !b.null())
        .filter_map(|b| ts(b.attr("value")?))
        .all(|d| {
            let d = d.get(..10).unwrap_or(&d);
            d.starts_with(born) || born.starts_with(d)
        })
}

/// The section a resource was read from, when it was read from a C-CDA.
pub fn read_from(v: &Value) -> Option<&str> {
    let ext = v.get("extension")?.as_array()?;
    ext.iter()
        .find(|e| e["url"] == FROM)?
        .get("valueString")?
        .as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_stamp_is_a_fhir_date_or_date_time() {
        assert_eq!(ts("2024"), Some("2024".into()));
        assert_eq!(ts("202403"), Some("2024-03".into()));
        assert_eq!(ts("20240315"), Some("2024-03-15".into()));
        assert_eq!(
            ts("20240315093000-0500"),
            Some("2024-03-15T09:30:00-05:00".into())
        );
        assert_eq!(
            ts("202403150930+0100"),
            Some("2024-03-15T09:30:00+01:00".into())
        );
        // A time without its zone is its day alone.
        assert_eq!(ts("20240315093000"), Some("2024-03-15".into()));
        assert_eq!(
            ts("20240315093000.123-0500"),
            Some("2024-03-15T09:30:00-05:00".into())
        );
        assert_eq!(ts("not a time"), None);
        assert_eq!(ts("20"), None);
    }

    #[test]
    fn a_document_that_is_not_a_ccda_gives_nothing() {
        assert!(resources("p", None, b"<?xml version=\"1.0\"?><feed/>").is_empty());
        assert!(resources("p", None, b"%PDF-1.7").is_empty());
        assert!(resources("p", None, b"<ClinicalDocument><unclosed>").is_empty());
        assert!(!is_ccda(b"<html>ClinicalDocument</html>"));
    }

    const RECORD: &[u8] = include_bytes!("../tests/fixtures/ccda/record.xml");

    fn read() -> Vec<Value> {
        resources("pat-0001", Some("2020-02-02"), RECORD)
    }

    fn of_type<'a>(all: &'a [Value], ty: &str) -> Vec<&'a Value> {
        all.iter().filter(|v| v["resourceType"] == ty).collect()
    }

    #[test]
    fn each_section_gives_its_resources() {
        let all = read();
        let count = |ty| of_type(&all, ty).len();
        assert_eq!(count("Condition"), 2, "the negated problem gives none");
        assert_eq!(count("MedicationStatement"), 1);
        assert_eq!(count("AllergyIntolerance"), 1);
        assert_eq!(count("Observation"), 4, "two results and two vital signs");
        assert_eq!(count("Immunization"), 2);
        assert_eq!(count("Encounter"), 1);
        assert_eq!(count("Procedure"), 1);
        assert_eq!(all.len(), 12, "the plan section is not read");
        for v in &all {
            let section = read_from(v).expect("each names its section");
            assert!(section.contains('-'), "{section}");
            // Nothing of the Binary it came in.
            assert!(!v.to_string().contains("bin-0001"), "{v}");
            assert!(v["id"].as_str().unwrap().starts_with("ccda-"));
            assert!(v["id"].as_str().unwrap().len() <= 64);
        }
    }

    /// The same document laid out again: other indentation, its narrative
    /// numbered again, attributes in another order.
    fn rendered_again(doc: &[u8]) -> Vec<u8> {
        let s = std::str::from_utf8(doc).unwrap();
        let s = s.replace("\n  ", "\n\t ").replace("><", ">\n<");
        let s = s
            .replace(" ID=\"", " ID=\"n-")
            .replace("value=\"#", "value=\"#n-");
        // Characters escaped another way, in text and in attributes.
        let s = s
            .replace("mmol/L", "mmol&#x2F;L")
            .replace("Example", "Ex&#97;mple");
        let s = s.replace(
            "<code code=\"314076\" codeSystem=\"2.16.840.1.113883.6.88\">",
            "<code codeSystem=\"2.16.840.1.113883.6.88\" code=\"314076\">",
        );
        assert_ne!(s, std::str::from_utf8(doc).unwrap());
        s.into_bytes()
    }

    #[test]
    fn a_document_laid_out_again_gives_the_same_resources() {
        let again = rendered_again(RECORD);
        assert_eq!(
            resources("pat-0001", Some("2020-02-02"), &again),
            resources("pat-0001", Some("2020-02-02"), RECORD)
        );
    }

    const ALIKE: &[u8] = include_bytes!("../tests/fixtures/ccda/alike.xml");

    /// Results alike but for their panel's date, or for the words their
    /// original text points at, are each their own, however laid out.
    #[test]
    fn entries_alike_but_for_their_panels_date_or_their_words_are_apart() {
        let ids = |v: Vec<Value>| v.iter().map(|r| r["id"].clone()).collect::<Vec<_>>();
        let all = ids(resources("pat-0001", None, ALIKE));
        assert_eq!(all.len(), 4);
        let unique: std::collections::BTreeSet<String> =
            all.iter().map(|i| i.to_string()).collect();
        assert_eq!(unique.len(), 4, "{all:?}");
        assert_eq!(
            ids(resources("pat-0001", None, &rendered_again(ALIKE))),
            all
        );
    }

    /// A document in another encoding than UTF-8, or with a stray byte, is
    /// still read.
    #[test]
    fn a_document_not_in_utf8_is_read() {
        let s = std::str::from_utf8(RECORD).unwrap();
        let s = s.replacen("encoding=\"UTF-8\"", "encoding=\"ISO-8859-1\"", 1);
        let mut bytes = s.replacen("Example", "Ex\u{1}ample", 1).into_bytes();
        let at = bytes.iter().position(|&b| b == 1).unwrap();
        bytes[at] = 0xE9; // é in ISO-8859-1, and no UTF-8
        assert!(std::str::from_utf8(&bytes).is_err());
        assert_eq!(
            resources("pat-0001", None, &bytes).len(),
            resources("pat-0001", None, RECORD).len()
        );
        assert_eq!(as_text(&bytes).matches("Exéample").count(), 1);
        // Beside a stray byte, a character in UTF-8 stays itself.
        let mixed = [b"5 \xC2\xB5g".as_slice(), b" \xFF ", "°C".as_bytes()].concat();
        assert_eq!(as_text(&mixed), "5 µg ÿ °C");
    }

    /// XML's own entities and character references are read; an entity a
    /// document declares is not, in text or in an attribute.
    #[test]
    fn only_xmls_own_entities_are_read() {
        let doc = br#"<?xml version="1.0"?>
<!DOCTYPE a [<!ENTITY big "EXPANDED">]>
<a title="x &amp; y &#x41; &big;">one &lt;two&gt; &amp; &#65;&#x42; &quot;&apos; &big; end</a>"#;
        let n = parse(doc).expect("well formed");
        assert_eq!(n.words(), "one <two> & AB \"' end");
        assert!(!n.attr("title").unwrap_or_default().contains("EXPANDED"));
        assert!(n.attr("title").unwrap_or_default().starts_with("x & y A"));
    }

    #[test]
    fn a_birth_date_matches_to_the_precision_both_give() {
        let of = |born| !resources("pat-0001", Some(born), RECORD).is_empty();
        for (born, matches) in [
            ("2020", true),
            ("2020-02", true),
            ("2020-02-02", true),
            ("2020-02-02T00:00:00Z", true),
            ("2021", false),
            ("2020-03", false),
            ("2020-02-03", false),
            ("2020-02-0é", false),
        ] {
            assert_eq!(of(born), matches, "{born}");
        }
    }

    #[test]
    fn ids_are_the_same_on_every_read_and_of_their_document() {
        let ids = |v: Vec<Value>| v.iter().map(|r| r["id"].clone()).collect::<Vec<_>>();
        assert_eq!(ids(read()), ids(read()));
        // A later rendering, under another Binary, gives the same entries.
        let again = resources("pat-0001", Some("2020-02-02"), RECORD);
        assert_eq!(ids(read()), ids(again));
        assert_ne!(ids(read()), ids(resources("pat-0002", None, RECORD)));
    }

    #[test]
    fn a_problem_has_its_code_dates_and_status() {
        let all = read();
        let c = of_type(&all, "Condition");
        assert_eq!(c[0]["code"]["coding"][0]["code"], "38341003");
        assert_eq!(c[0]["code"]["text"], "Example condition");
        assert_eq!(c[0]["onsetDateTime"], "2024-03-01");
        assert_eq!(c[0]["recordedDate"], "2024-03-01T10:15:00-05:00");
        assert_eq!(c[0]["clinicalStatus"]["coding"][0]["code"], "active");
        assert_eq!(c[0]["subject"]["reference"], "Patient/pat-0001");
        assert_eq!(read_from(c[0]).unwrap(), "11450-4");
        assert_eq!(c[1]["clinicalStatus"]["coding"][0]["code"], "resolved");
        assert_eq!(c[1]["abatementDateTime"], "2024-01-24");
        assert_eq!(c[1]["code"]["coding"][1]["system"], crate::normalize::ICD10);
    }

    #[test]
    fn a_medication_has_its_drug_period_and_sig() {
        let all = read();
        let m = of_type(&all, "MedicationStatement")[0];
        assert_eq!(m["status"], "active");
        assert_eq!(
            m["medicationCodeableConcept"]["coding"][0]["system"],
            crate::normalize::RXNORM
        );
        assert_eq!(m["medicationCodeableConcept"]["text"], "Example tablet");
        assert_eq!(m["effectivePeriod"]["start"], "2024-03-01");
        assert!(
            m["effectivePeriod"].get("end").is_none(),
            "a high of NI is no end"
        );
        // Its words in their order, a line break between two of them.
        assert_eq!(m["dosage"][0]["text"], "One tablet by mouth each morning");
    }

    #[test]
    fn an_allergy_has_its_substance_reaction_and_criticality() {
        let all = read();
        let a = of_type(&all, "AllergyIntolerance")[0];
        assert_eq!(a["code"]["coding"][0]["code"], "7980");
        assert_eq!(a["code"]["text"], "Example drug");
        assert_eq!(a["onsetDateTime"], "2020");
        assert_eq!(a["criticality"], "high");
        assert_eq!(
            a["reaction"][0]["manifestation"][0]["text"],
            "Example reaction"
        );
        assert_eq!(a["patient"]["reference"], "Patient/pat-0001");
    }

    #[test]
    fn a_result_has_its_value_range_and_interpretation() {
        let all = read();
        let o = of_type(&all, "Observation");
        assert_eq!(o[0]["category"][0]["coding"][0]["code"], "laboratory");
        assert_eq!(o[0]["valueQuantity"]["value"].to_string(), "5.50");
        assert_eq!(o[0]["valueQuantity"]["unit"], "mmol/L");
        assert_eq!(
            o[0]["referenceRange"][0]["low"]["value"].to_string(),
            "3.90"
        );
        assert_eq!(o[0]["referenceRange"][0]["high"]["unit"], "mmol/L");
        assert_eq!(o[0]["interpretation"][0]["coding"][0]["code"], "N");
        assert_eq!(o[0]["effectiveDateTime"], "2024-03-01T08:30:00-05:00");
        assert_eq!(o[1]["valueString"], "equal to 1:40");
        assert_eq!(
            o[1]["referenceRange"][0]["text"],
            "Negative, less than 1:40"
        );
        // A result with no time of its own has its panel's.
        assert_eq!(o[1]["effectiveDateTime"], "2024-03-01T08:30:00-05:00");
        assert_eq!(o[2]["category"][0]["coding"][0]["code"], "vital-signs");
        assert_eq!(o[3]["effectiveDateTime"], "2024-03-01T08:15:00-05:00");
    }

    #[test]
    fn an_immunization_not_given_says_so() {
        let all = read();
        let i = of_type(&all, "Immunization");
        assert_eq!(i[0]["status"], "completed");
        assert_eq!(
            i[0]["vaccineCode"]["coding"][0]["system"],
            crate::normalize::CVX
        );
        assert_eq!(i[0]["occurrenceDateTime"], "2023-10-15");
        assert_eq!(i[0]["lotNumber"], "LOT-0001");
        assert_eq!(i[1]["status"], "not-done");
        assert_eq!(i[1]["statusReason"]["coding"][0]["code"], "PATOBJ");
    }

    #[test]
    fn an_encounter_has_its_clinician_place_and_diagnosis() {
        let all = read();
        let e = of_type(&all, "Encounter")[0];
        assert_eq!(e["type"][0]["coding"][0]["code"], "99213");
        assert_eq!(e["period"]["start"], "2024-03-01T08:00:00-05:00");
        assert_eq!(
            e["participant"][0]["individual"]["display"],
            "Example Clinician"
        );
        assert_eq!(
            e["location"][0]["location"]["display"],
            "Example Health Clinic"
        );
        assert_eq!(e["reasonCode"][0]["coding"][0]["code"], "38341003");
        let p = of_type(&all, "Procedure")[0];
        assert_eq!(p["status"], "completed");
        assert_eq!(p["performedPeriod"]["end"], "2024-02-05T10:15:00-05:00");
        assert_eq!(p["code"]["text"], "Example procedure");
    }

    #[test]
    fn each_resource_is_a_record_medrec_reads() {
        let prov = crate::model::Provenance {
            source: crate::model::ProvenanceSource {
                kind: "portal".into(),
                cli: Some("ecw".into()),
                cli_version: None,
                organization_id: None,
                fhir_base: None,
            },
            method: "portal".into(),
            source_resource: None,
            fetched_at: None,
            filed_at: "2024-06-01T00:00:00Z".into(),
            raw_path: None,
            classified_by: None,
            derived_from: None,
            filed_by: "medrec test".into(),
        };
        let all = read();
        let kinds: Vec<String> = all
            .iter()
            .map(|v| {
                crate::normalize::record(v, prov.clone())
                    .expect("a record")
                    .kind
            })
            .collect();
        for k in [
            "condition",
            "medication",
            "allergy",
            "result",
            "immunization",
            "encounter",
            "procedure",
        ] {
            assert!(kinds.iter().any(|x| x == k), "{k}");
        }
    }

    #[test]
    fn a_decimal_keeps_its_spelling() {
        assert_eq!(number("1.50").map(|n| n.to_string()), Some("1.50".into()));
        assert_eq!(number("-2").map(|n| n.to_string()), Some("-2".into()));
        assert_eq!(number("1.2.3"), None);
        assert_eq!(number(".5").map(|n| n.to_string()), Some("0.5".into()));
        assert_eq!(number("+0140.").map(|n| n.to_string()), Some("140".into()));
        assert_eq!(
            number("-00.25").map(|n| n.to_string()),
            Some("-0.25".into())
        );
        assert_eq!(number("1.5E2").and_then(|n| n.as_f64()), Some(150.0));
        assert_eq!(number("."), None);
        assert_eq!(number("1e"), None);
        assert_eq!(number("less than 5"), None);
        assert_eq!(number(""), None);
    }

    const EDGES: &[u8] = include_bytes!("../tests/fixtures/ccda/edges.xml");

    #[test]
    fn what_did_not_happen_or_is_not_known_gives_nothing_and_shared_ids_lose_nothing() {
        let all = resources("pat-0001", Some("2020-02-02"), EDGES);
        let count = |ty| of_type(&all, ty).len();
        // The section known by its LOINC code alone gives its done
        // procedure, not its planned one; the same code in another system
        // is no section medrec reads.
        assert_eq!(count("Procedure"), 1, "{all:?}");
        assert_eq!(
            of_type(&all, "Procedure")[0]["performedDateTime"],
            "2024-02-05"
        );
        assert_eq!(count("MedicationStatement"), 0, "no known medicines");
        assert_eq!(count("AllergyIntolerance"), 0, "no known allergies");
        assert_eq!(count("Immunization"), 0, "a planned dose");
        // Three results sharing an id are three.
        let obs = of_type(&all, "Observation");
        assert_eq!(obs.len(), 3);
        let of = |code: &str| {
            obs.iter()
                .find(|o| o["code"]["coding"][0]["code"] == code)
                .copied()
                .unwrap()
        };
        assert_eq!(of("2345-7")["valueQuantity"]["value"].to_string(), "0.5");
        assert_eq!(of("2951-2")["valueQuantity"]["value"].to_string(), "140");
        assert_eq!(of("2823-3")["valueString"], "less than 5 mmol/L");
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn a_document_of_a_patient_born_another_day_gives_nothing() {
        assert!(resources("pat-0001", Some("1990-01-01"), EDGES).is_empty());
        assert!(resources("pat-0001", Some("1990-01-01"), RECORD).is_empty());
        // With no birth date in the stream, the document is the patient's.
        assert_eq!(resources("pat-0001", None, EDGES).len(), 4);
    }

    #[test]
    fn mixed_content_keeps_its_order() {
        let n = parse(b"<td>Take <content>two</content> tablets<br/>daily</td>").unwrap();
        assert_eq!(n.words(), "Take two tablets daily");
    }
}
