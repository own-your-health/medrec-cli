//! The records folder's data model (docs/data-contract.md). Field names
//! follow FHIR element names where a FHIR shape exists; codes keep
//! `{system, code, display}`. Everything here is plain JSON in the folder.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const HOUSEHOLD_SCHEMA: &str = "medrec-household/v1";
pub const INDEX_SCHEMA: &str = "medrec-index/v1";
pub const TEXT_SCHEMA: &str = "medrec-text/v1";
pub const REVIEW_SCHEMA: &str = "medrec-review/v1";
pub const STUDY_SCHEMA: &str = "medrec-study/v1";
/// The layout version `household.json` declares. A newer one is refused.
pub const FORMAT: u32 = 1;

fn is_false(b: &bool) -> bool {
    !*b
}

/// `household.json`: people, organizations and sources.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Household {
    pub schema: String,
    pub format: u32,
    /// Random id of this records folder, so a mount and a remote can be
    /// told to be the same folder.
    pub folder_id: String,
    pub rev: u64,
    pub created_at: String,
    #[serde(default)]
    pub people: Vec<Person>,
    #[serde(default)]
    pub organizations: Vec<Organization>,
    #[serde(default)]
    pub sources: Vec<Source>,
}

impl Household {
    pub fn new(folder_id: &str) -> Self {
        Household {
            schema: HOUSEHOLD_SCHEMA.into(),
            format: FORMAT,
            folder_id: folder_id.into(),
            rev: 0,
            created_at: now_rfc3339(),
            people: Vec::new(),
            organizations: Vec::new(),
            sources: Vec::new(),
        }
    }

    pub fn person(&self, id: &str) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    pub fn person_mut(&mut self, id: &str) -> Option<&mut Person> {
        self.people.iter_mut().find(|p| p.id == id)
    }

    /// Whether an answer that cannot say who asks shows everything: every
    /// adult is a viewer, and every viewer sees everything. An adult who was
    /// never set keeps their private items to themselves, whatever the
    /// others are set to; a child is in their guardians' answers. A
    /// household with no viewers keeps the private rules.
    pub fn all_see_everything(&self) -> bool {
        let mut viewers = self.people.iter().filter(|p| p.is_viewer()).peekable();
        let adults_set = self.people.iter().all(|p| !p.adult || p.is_viewer());
        adults_set && viewers.peek().is_some() && viewers.all(|p| p.sees() == Sees::Everything)
    }

    pub fn name_of(&self, id: &str) -> String {
        match self.person(id) {
            Some(p) => p.name.clone(),
            None => id.into(),
        }
    }
}

/// A household member. `id` is opaque and stable; `folder` is the
/// person's folder in the records folder, fixed when they were added.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth_date: Option<String>,
    /// Adults can be guardians.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adult: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardians: Vec<String>,
    /// Other spellings of the name, for classifying documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Identifiers per source: MRNs, a portal's patient id, a member id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identifiers: Vec<Identifier>,
    #[serde(default, skip_serializing_if = "Links::is_empty")]
    pub links: Links,
    /// What this person sees of the others' private items, when they read
    /// the household's records (0.9.21 and later). Absent is
    /// [`Sees::PrivateRules`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sees: Option<Sees>,
    /// The accounts that sign in to readers as this person (0.9.21 and
    /// later). Kept in the records folder only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<Account>,
    pub created_at: String,
}

/// What a reader shows a person of the household's private items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sees {
    /// Every item, each private one with its tag: nothing left out or
    /// counted apart.
    Everything,
    /// The private rules: another person's private items show only in
    /// that person's own answers.
    PrivateRules,
}

impl Sees {
    pub fn as_str(self) -> &'static str {
        match self {
            Sees::Everything => "everything",
            Sees::PrivateRules => "private-rules",
        }
    }
}

/// An account that signs in to a reader as a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// `google`.
    pub provider: String,
    pub email: String,
}

impl Account {
    pub fn is(&self, provider: &str, email: &str) -> bool {
        self.provider.eq_ignore_ascii_case(provider) && self.email.eq_ignore_ascii_case(email)
    }
}

impl Person {
    /// What this person sees, as a viewer: absent is the private rules.
    pub fn sees(&self) -> Sees {
        self.sees.unwrap_or(Sees::PrivateRules)
    }

    /// Whether the person is a viewer: has a `sees` or an account.
    pub fn is_viewer(&self) -> bool {
        self.sees.is_some() || !self.accounts.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identifier {
    /// Where the identifier is valid: `mychart:<org>`, an organization name.
    pub source: String,
    pub value: String,
    /// `mrn`, `patient`, `member`, … (free text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Links to Huishouden (PLAN §9). Fields only: medrec writes nothing to
/// Huishouden in phase 1.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Links {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huishouden_health_person: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baby_profile: Option<String>,
}

impl Links {
    pub fn is_empty(&self) -> bool {
        self.huishouden_health_person.is_none() && self.baby_profile.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fhir_base: Option<String>,
}

/// Where a person's records come from (FHIR `Organization` + `Endpoint`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    /// `fhir`, `scan`, `drive`, `email`, `manual`, `huishouden`.
    pub kind: String,
    pub person: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fhir_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patient_id: Option<String>,
    /// The provider's own name for the patient (the stream header's
    /// `patient.label`), which its `--patient` also takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patient_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull: Option<String>,
}

/// `_review/review.json`: what intake could not decide.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewQueue {
    pub schema: String,
    pub rev: u64,
    #[serde(default)]
    pub items: Vec<ReviewItem>,
}

impl Default for ReviewQueue {
    fn default() -> Self {
        ReviewQueue {
            schema: REVIEW_SCHEMA.into(),
            rev: 0,
            items: Vec::new(),
        }
    }
}

/// A document intake kept but could not file: its person, date or type was
/// not certain, or what organize-scans said disagreed with what medrec
/// found. The file sits in `_review/` until `medrec review` files it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewItem {
    pub id: String,
    /// Path in the records folder (`_review/<name>`).
    pub path: String,
    pub sha256: String,
    pub md5: String,
    pub size: u64,
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    pub original_name: String,
    pub received_at: String,
    pub origin: Origin,
    /// Why it waits: `unsure` fields, or a disagreement.
    pub reasons: Vec<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_info: Option<TextInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub minhash: Vec<u32>,
    pub classification: Value,
    /// Who classified it before medrec, when someone did
    /// (`organize-scans`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classified_by: Option<String>,
}

/// How a document reached the records folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Origin {
    /// `file`, `inbox`, `drive`, `fhir`, `review`.
    pub kind: String,
    /// The file name as received (never a full local path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `copied` or `moved`.
    pub action: String,
}

/// Extracted text, as stored beside the index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextInfo {
    pub chars: usize,
    /// `pdftotext 26.10.0`, `tesseract 5.5.4`, `xml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `<Person>/index.json`: the normalized index of the files and the raw
/// records beside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonIndex {
    pub schema: String,
    pub person: String,
    pub rev: u64,
    #[serde(default)]
    pub documents: Vec<Document>,
    #[serde(default)]
    pub records: Vec<Record>,
    #[serde(default)]
    pub studies: Vec<ImagingStudy>,
    #[serde(default)]
    pub imports: Vec<ImportRun>,
    /// The ids left out because they are about somebody else
    /// ([`crate::about`]): an index with any is for reading only.
    #[serde(skip)]
    pub about_another: Vec<String>,
}

impl PersonIndex {
    pub fn new(person: &str) -> Self {
        PersonIndex {
            schema: INDEX_SCHEMA.into(),
            person: person.into(),
            rev: 0,
            documents: Vec::new(),
            records: Vec::new(),
            studies: Vec::new(),
            imports: Vec::new(),
            about_another: Vec::new(),
        }
    }
}

/// `<Person>/text.json`: extracted text per document, apart from the index
/// so listing documents never downloads every page of text. Derived.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonText {
    pub schema: String,
    pub person: String,
    #[serde(default)]
    pub texts: BTreeMap<String, String>,
}

impl PersonText {
    pub fn new(person: &str) -> Self {
        PersonText {
            schema: TEXT_SCHEMA.into(),
            person: person.into(),
            texts: BTreeMap::new(),
        }
    }
}

/// A filed file (FHIR `DocumentReference` + `Binary`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    /// Path in the records folder (`<Person>/Documents/<YYYY>/<name>`).
    pub path: String,
    /// SHA-256 of the bytes: the document's identity.
    pub sha256: String,
    /// MD5, the hash Drive keeps, so `verify` checks without downloading.
    pub md5: String,
    pub size: u64,
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// House vocabulary (`lab_report`, `eob`, …), see `doctype`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    /// LOINC document code where one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loinc: Option<String>,
    /// Date of service, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    pub filed_at: String,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub near_duplicates: Vec<NearDuplicate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub minhash: Vec<u32>,
    /// Renderings later imports served of this document, with other bytes
    /// and the same text, and so filed nothing: each distinct one once, its
    /// hash and when it was first fetched. Its raw Binary stays in the raw
    /// folder; served again, it is a duplicate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub renderings: Vec<Rendering>,
    /// What intake detected and how each field was decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<Value>,
    /// A bill's statement, as its text gives it (0.2.9 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement: Option<Statement>,
    /// The bill filed before that is the same statement (a scan and the
    /// portal's PDF of one bill), by [`crate::bill::same_statement`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_statement_as: Option<String>,
    /// What its text says on the lines it labels: follow-ups, and drugs with
    /// their directions ([`crate::paper`], 0.9.12 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<crate::paper::Fields>,
    pub provenance: Provenance,
    /// Where else the same bytes came from: another Binary of its source's or
    /// of another's, and the household (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_from: Vec<Provenance>,
    /// What each of its sources says of it, where several serve it, or one
    /// says or said it is entered in error (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
    /// When a source said it is entered in error (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<InError>,
    /// What its sources gave, then or now, that the rules of what is private
    /// read and it does not show (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given: Vec<crate::given::GivenPaper>,
}

impl Document {
    /// Where it came from: the one that filed it, then the others.
    pub fn provenances(&self) -> impl Iterator<Item = &Provenance> {
        std::iter::once(&self.provenance).chain(&self.also_from)
    }

    /// Note that the household has it too, as a file of its own. Whether that
    /// was not known.
    pub fn held_by_household(&mut self, origin: &str) -> bool {
        let known = self.provenances().any(|p| p.source.cli.is_none());
        if !known {
            let drive = origin == "drive";
            self.also_from.push(Provenance {
                source: ProvenanceSource {
                    kind: if drive { "drive" } else { "scan" }.into(),
                    cli: None,
                    cli_version: None,
                    organization_id: None,
                    fhir_base: None,
                },
                method: "file".into(),
                source_resource: None,
                fetched_at: None,
                filed_at: now_rfc3339(),
                raw_path: None,
                classified_by: None,
                derived_from: None,
                filed_by: filed_by(),
            });
        }
        !known
    }

    /// As [`Record::say`].
    pub fn say(&mut self, word: &Word) -> bool {
        let words = said(&self.words, self.provenances(), word);
        say(&mut self.words, words)
    }
}

/// What a bill's or a receipt's paper says: each field only where the text
/// labels it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    /// `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_due: Option<Amount>,
    /// `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    /// The account number as printed, upper-cased; a masked one keeps its
    /// mask (`****0123`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// A receipt's: what was paid (0.9.1 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_paid: Option<Amount>,
    /// A receipt's: the day it was paid, `YYYY-MM-DD` (0.9.1 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_on: Option<String>,
    /// The number the paper gives to call with questions, as
    /// `NNN-NNN-NNNN` (0.9.1 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    /// Where `amount_due` was read from when no label gives it:
    /// `only_amount`, an invoice's only amount (0.9.13 and later). Absent
    /// when a label gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_due_from: Option<String>,
}

/// An amount as printed: a plain decimal with two places (`1234.56`,
/// `-12.00` for a credit), and its currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    pub amount: String,
    pub currency: String,
}

/// A rendering of a document that an import did not file: see
/// [`Document::renderings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rendering {
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearDuplicate {
    pub document: String,
    /// Estimated Jaccard similarity of the normalized text, 0..1.
    pub similarity: f32,
}

/// A normalized clinical fact (one row of the index), derived from raw
/// resources, which stay beside it verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// `encounter`, `result`, `report`, `condition`, `medication`,
    /// `allergy`, `immunization`, `procedure`, `coverage`, `claim`, `bill`.
    pub kind: String,
    /// The merge key: kind + code + date, so the same fact from two sources
    /// is one record with two provenances.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Kind-specific fields, named as FHIR names them.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub fields: serde_json::Map<String, Value>,
    /// What the source says of the providers `fields` print, beyond their
    /// names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderRef>,
    /// What each of its sources says: of every condition, allergy and
    /// medicine, and of another kind and a fill where several sources state
    /// it, or one says or said it is entered in error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
    /// When a source said it is entered in error (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<InError>,
    /// The raw file its status and fields are of, where it has words and
    /// several provenances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields_from: Option<String>,
    /// What its sources gave, then or now, that the rules of what is private
    /// read and it does not show (0.9.9 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given: Vec<crate::given::Given>,
    /// The codes of a reading's parts that have no value, of one read from its
    /// resource: kept in `given`, where a list or a search has none of it.
    #[serde(skip)]
    pub absent: Vec<Code>,
    /// The results a panel or a report lists, as raw files under their source,
    /// by the raw file that lists them (0.9.10 and later).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lists: BTreeMap<String, Vec<String>>,
    /// The questionnaires that list this result, then or now (0.9.10 and
    /// later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listed_by: Vec<Listed>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<String>,
    pub provenance: Vec<Provenance>,
}

/// A panel or a report that lists a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
}

impl Record {
    /// Put a source's word in place of the one it had, the words in the order
    /// of the provenances they are of; one whose provenance is gone goes.
    /// Whether that changes them.
    pub fn say(&mut self, word: &Word) -> bool {
        let words = said(&self.words, self.provenance.iter(), word);
        say(&mut self.words, words)
    }
}

fn said<'a>(
    words: &[Word],
    provenances: impl Iterator<Item = &'a Provenance>,
    word: &Word,
) -> Vec<Word> {
    let of = |p: &Provenance| {
        let path = p.raw_path.as_ref()?;
        if *path == word.raw_path {
            return Some(word.clone());
        }
        words.iter().find(|w| w.raw_path == *path).cloned()
    };
    provenances.filter_map(of).collect()
}

/// Whether the words say otherwise than those they replace: which version one
/// is of, and when it was read, says nothing.
fn say(words: &mut Vec<Word>, now: Vec<Word>) -> bool {
    let says = |w: &Word| Word {
        version: None,
        read: None,
        ..w.clone()
    };
    let changed = !words.iter().map(says).eq(now.iter().map(says));
    *words = now;
    changed
}

/// A time a source said an item is entered in error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InError {
    /// The raw file that says or said so: one of its provenances'.
    pub raw_path: String,
    /// When medrec first read it saying so.
    pub from: String,
    /// When medrec first read a later version that does not. Absent while it
    /// says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl InError {
    /// Note in an item's history what a source's word is, read first at `at`.
    /// Whether that changes it.
    pub fn note(history: &mut Vec<InError>, word: &Word, at: &str) -> bool {
        let open = history
            .iter_mut()
            .find(|e| e.raw_path == word.raw_path && e.until.is_none());
        match (open, word.in_error()) {
            (None, true) => history.push(InError {
                raw_path: word.raw_path.clone(),
                from: at.into(),
                until: None,
            }),
            (Some(e), false) => e.until = Some(at.into()),
            _ => return false,
        }
        true
    }
}

/// What one source says of a record or a paper.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    /// The raw file it is read from, which is one of the record's
    /// provenances'.
    pub raw_path: String,
    /// The source's own code: a condition's or an allergy's clinical status,
    /// another record's status, the status of what describes a paper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The code of the verification status; of a paper, of its `docStatus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// When a condition ended, as a date or as the source puts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abatement: Option<String>,
    /// The day a medicine ends, and what of it does (`dosage`,
    /// `prescription` or `taking`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_of: Option<String>,
    /// The version import read into the record: the first 16 hex of its
    /// content's digest. Reindex leaves it, so an import cut short after its
    /// raw files is seen by the next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// When a paper's was last read. A record's is its provenance's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<String>,
}

impl Word {
    /// Whether its source says it is entered in error.
    pub fn in_error(&self) -> bool {
        [&self.status, &self.verification]
            .into_iter()
            .flatten()
            .any(|s| crate::standing::code(Some(s)) == "entered-in-error")
    }
}

/// Who a field of a record prints, as its source identifies them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRef {
    /// The field that prints the provider.
    pub field: String,
    /// The National Provider Identifier, when its check digit holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npi: Option<String>,
    /// The state of the address the source gives, as two letters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// That address's city, as the source writes it: empty when it gives
    /// none. Absent when an earlier medrec read the address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Code {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

/// A dated note, kept in `<Person>/notes.md` (that file is the source).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub date: String,
    /// Who wrote it (the `me` setting's person), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Document or record ids the note is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub about: Vec<String>,
}

/// One `medrec import` run. Its resources are under `source_dir`, one
/// verbatim file per resource.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRun {
    pub id: String,
    /// `<Person>/Records/<source>/`.
    pub source_dir: String,
    /// SHA-256 of the whole stream as received.
    pub stream_sha256: String,
    pub stream_bytes: u64,
    pub cli: String,
    pub cli_version: String,
    pub organization: String,
    pub patient_id: String,
    pub pulled_at: String,
    /// Whether it was of downloaded files, not through a sign-in (0.9.10 and
    /// later; absent in a run filed before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_files: Option<bool>,
    pub imported_at: String,
    pub counts: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<pk_med_records::Skip>,
    pub records_added: usize,
    pub records_updated: usize,
    pub records_unchanged: usize,
    /// Versions older than the one filed, which stayed (0.2.7 and later;
    /// 0 in a run filed before).
    #[serde(default)]
    pub records_older: usize,
    /// Records the source gave before and did not now (0.9.10 and later),
    /// where that can be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_not_served: Option<usize>,
    pub resources_written: usize,
    pub resources_unchanged: usize,
    pub documents_added: usize,
}

/// An imaging study (FHIR `ImagingStudy`), its files kept as received
/// under `path`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagingStudy {
    pub id: String,
    pub study_uid: String,
    /// `<Person>/Imaging/<date>_<modality>_<body part>_<facility>/`.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_part: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accession: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referring: Option<String>,
    pub series: Vec<ImagingSeries>,
    pub instances: usize,
    pub size: u64,
    /// The radiology report: a document or record id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// Each filed file's MD5, by its path in the study folder, so `verify`
    /// sees a file whose bytes changed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, String>,
    pub filed_at: String,
    pub provenance: Vec<Provenance>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagingSeries {
    pub uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// SOPInstanceUID → file name in the study folder, so a second copy of
    /// the study adds only what is new.
    pub instances: BTreeMap<String, String>,
}

/// Where a record came from: `provenance/v1`, medical-common's
/// `pk-med-records` types.
pub use pk_med_records::dto::DerivedFrom;
pub use pk_med_records::{Provenance, ProvenanceSource, SourceResource};

pub fn filed_by() -> String {
    format!("medrec {}", env!("CARGO_PKG_VERSION"))
}

pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    pk_cli_core::dates::fmt_rfc3339(secs)
}

pub fn today() -> String {
    pk_cli_core::dates::fmt_iso(pk_cli_core::dates::today_local())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn household(people: serde_json::Value) -> Household {
        serde_json::from_value(json!({
            "schema": "medrec-household/v1", "format": 1, "folder_id": "f_test", "rev": 1,
            "created_at": "2026-01-01T00:00:00Z", "people": people,
            "organizations": [], "sources": []}))
        .unwrap()
    }

    fn person(id: &str, more: serde_json::Value) -> serde_json::Value {
        let mut p =
            json!({"id": id, "name": id, "folder": id, "created_at": "2026-01-01T00:00:00Z"});
        p.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        p
    }

    /// No viewer keeps the private rules; every viewer must see everything;
    /// a person who is no viewer (a child) changes nothing.
    #[test]
    fn the_household_sees_everything_only_when_every_viewer_does() {
        let none = household(json!([person("p_a", json!({})), person("p_b", json!({}))]));
        assert!(!none.all_see_everything());
        let both = household(json!([
            person("p_a", json!({"sees": "everything"})),
            person("p_b", json!({"sees": "everything"})),
            person("p_c", json!({})),
        ]));
        assert!(both.all_see_everything());
        let one = household(json!([
            person("p_a", json!({"sees": "everything"})),
            person(
                "p_b",
                json!({"accounts": [{"provider": "google", "email": "b@example.com"}]})
            ),
        ]));
        assert!(
            !one.all_see_everything(),
            "an account alone is the private rules"
        );
        let unset_adult = household(json!([
            person("p_a", json!({"sees": "everything", "adult": true})),
            person("p_b", json!({"adult": true})),
        ]));
        assert!(
            !unset_adult.all_see_everything(),
            "an adult never set keeps theirs"
        );
        let p: Person = serde_json::from_value(person("p_a", json!({}))).unwrap();
        let text = serde_json::to_string(&p).unwrap();
        assert!(
            !text.contains("sees") && !text.contains("accounts"),
            "{text}"
        );
        let a = Account {
            provider: "google".into(),
            email: "B@example.com".into(),
        };
        assert!(a.is("Google", "b@example.com"));
    }
}
