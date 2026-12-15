//! A person's `marks.json` (`medrec-marks/v1`): what the household marked on
//! their papers and records that no rule decides. Bills marked paid
//! (`crate::bills`), their payment plans (`crate::plans`), items marked private or not (`crate::private`), what
//! they say of a provider (`crate::corrections`) and the clinicians they say
//! are of no private area (`crate::clinicians`). It is a file of its own so
//! that a medrec before 0.9.1, which rewrites `overrides.json` with only the
//! fields it knows, never drops a mark.

use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::Person;

pub const SCHEMA: &str = "medrec-marks/v1";

pub fn rel(p: &Person) -> String {
    format!("{}/marks.json", p.folder)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Marks {
    pub schema: String,
    pub person: String,
    /// Bills the household marked paid.
    #[serde(default)]
    pub payments: Vec<crate::bills::Payment>,
    /// The requests whose payments they took back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub payments_undone: Vec<crate::bills::Undone>,
    /// The payment plans they recorded on bills (0.12.0 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<crate::plans::Plan>,
    /// Items the household marked private, or not, over the rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub private: Vec<crate::private::Mark>,
    /// What the household says of the providers their items print.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<crate::corrections::Correction>,
    /// What they took back of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers_undone: Vec<crate::corrections::Undone>,
    /// Clinicians they said are of no private area (0.9.10 and later).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clinicians: Vec<crate::clinicians::Opened>,
    /// The card charges `medrec bills cards --write` kept, each of an
    /// organization the person's events are of (0.9.20 and later). A write
    /// replaces those of the days it read, except a day Spending cut short
    /// that it does not give again, and keeps those of other days
    /// ([`crate::cards::merged`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<crate::cards::Charge>,
    /// The Spending ids of refunds a write applied to a kept charge, or that
    /// cancelled a charge of a shop of the person's visits in a read (0.9.20
    /// and later), so that none cancels twice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards_refunds: Vec<String>,
    /// When the last write read Spending, and the first and last days it
    /// read (`YYYY-MM-DD`): of that write only, not of every charge kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cards_read: Option<crate::cards::ReadAt>,
    /// What a later medrec writes here, kept as it is.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Marks {
    pub fn new(person: &str) -> Self {
        Marks {
            schema: SCHEMA.into(),
            person: person.into(),
            payments: Vec::new(),
            payments_undone: Vec::new(),
            plans: Vec::new(),
            private: Vec::new(),
            providers: Vec::new(),
            providers_undone: Vec::new(),
            clinicians: Vec::new(),
            cards: Vec::new(),
            cards_refunds: Vec::new(),
            cards_read: None,
            other: Map::new(),
        }
    }
}

/// What a request that would open something the rules hold private is
/// answered. It names no item: a shared screen shows it.
pub const KEPT_PRIVATE: &str =
    "something in it is kept off shared screens, and that can be changed at the Mac";

/// How long what was taken back is kept: longer than any request is
/// answered late.
pub const UNDONE_KEEP_SECS: i64 = 90 * 86_400;

/// What was being done when the folder failed.
pub const READ: &str = "reading the person's marks.json";
pub const WRITE: &str = "writing the person's marks.json";
pub const READ_DECISIONS: &str = "reading the person's overrides.json";
pub const WRITE_DECISIONS: &str = "writing the person's overrides.json";
pub const RECORDS: &str = "reading the person's records";
pub const LABELS: &str = "reading the person's provider labels";

/// Why a decision of the household's was not written to a person's
/// `marks.json` or `overrides.json`.
#[derive(Debug)]
pub enum Failed {
    /// It names what is not the person's, or says what cannot be.
    Refused(CliError),
    /// It is a request, and something the rules hold private would open
    /// (`private::opens`).
    KeptPrivate,
    /// It marks a payment on a source's bill, or a statement it lists, which
    /// give their payments from the source (`bills::FROM_SOURCE`).
    FromSource(String),
    /// The folder did not give or take a file, whatever the error's kind: a
    /// Drive file that is gone is a "not found" too. The error's message can
    /// quote the file.
    Folder {
        doing: &'static str,
        error: CliError,
    },
}

/// The folder failed at `doing`.
pub fn failed(doing: &'static str) -> impl Fn(CliError) -> Failed {
    move |error| Failed::Folder { doing, error }
}

impl From<Failed> for CliError {
    fn from(f: Failed) -> CliError {
        match f {
            Failed::Refused(error) | Failed::Folder { error, .. } => error,
            Failed::KeptPrivate => CliError::Usage(KEPT_PRIVATE.into()),
            Failed::FromSource(m) => CliError::Usage(m),
        }
    }
}
