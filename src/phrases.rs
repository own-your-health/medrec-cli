//! The household's rare names, for a leak check (`medrec phrases`): what a
//! public file must never carry, cut to the checker's limits. Generic words
//! and the names of public code tables are left out, so ordinary code is not
//! blocked by them.

use std::collections::BTreeSet;

use pk_cli_core::CliError;

use crate::folder::Folder;
use crate::model::{Household, PersonIndex};

/// The most words a phrase keeps: a longer name is cut to its first ones.
pub const MAX_WORDS: usize = 6;
/// The fewest letters and digits a phrase has.
pub const MIN_CHARS: usize = 5;

/// The record fields that print a clinician or a practice.
const NAMED_BY: &[&str] = &[
    "provider",
    "practitioner",
    "prescriber",
    "performer",
    "from",
];

/// Words that say nothing of whom or where on their own. A phrase made only
/// of these (and numbers) is left out.
const GENERIC: &[&str] = &[
    "a",
    "about",
    "account",
    "adult",
    "after",
    "all",
    "an",
    "and",
    "annual",
    "appointment",
    "assessment",
    "at",
    "authorization",
    "basic",
    "benefits",
    "bill",
    "billing",
    "blood",
    "by",
    "card",
    "cardiology",
    "care",
    "center",
    "centre",
    "check",
    "child",
    "claim",
    "claims",
    "clinic",
    "clinical",
    "complete",
    "comprehensive",
    "consent",
    "consult",
    "consultation",
    "copy",
    "ct",
    "dental",
    "department",
    "dept",
    "dermatology",
    "diagnostic",
    "discharge",
    "do",
    "doctor",
    "document",
    "documents",
    "dr",
    "education",
    "emergency",
    "eob",
    "established",
    "exam",
    "examination",
    "explanation",
    "eye",
    "family",
    "follow",
    "follow-up",
    "for",
    "form",
    "forms",
    "from",
    "general",
    "group",
    "health",
    "healthcare",
    "history",
    "home",
    "hospital",
    "image",
    "images",
    "imaging",
    "immunization",
    "immunizations",
    "in",
    "inc",
    "instructions",
    "insurance",
    "intake",
    "internal",
    "lab",
    "labs",
    "laboratory",
    "letter",
    "list",
    "llc",
    "md",
    "medical",
    "medication",
    "medications",
    "medicine",
    "mri",
    "my",
    "new",
    "note",
    "notes",
    "np",
    "nurse",
    "of",
    "office",
    "on",
    "or",
    "order",
    "orders",
    "our",
    "pa",
    "page",
    "pages",
    "panel",
    "patient",
    "pathology",
    "pc",
    "pediatric",
    "pediatrics",
    "pharmacy",
    "physical",
    "physician",
    "physicians",
    "plan",
    "portal",
    "practice",
    "practitioner",
    "prescription",
    "primary",
    "progress",
    "provider",
    "questionnaire",
    "radiology",
    "receipt",
    "record",
    "records",
    "referral",
    "report",
    "reports",
    "request",
    "requisition",
    "result",
    "results",
    "review",
    "rn",
    "routine",
    "scan",
    "screening",
    "service",
    "services",
    "specimen",
    "statement",
    "summary",
    "system",
    "systems",
    "telehealth",
    "telephone",
    "test",
    "tests",
    "the",
    "to",
    "ultrasound",
    "unknown",
    "up",
    "urgent",
    "vaccine",
    "vaccines",
    "video",
    "virtual",
    "vision",
    "visit",
    "visits",
    "well",
    "with",
    "x-ray",
    "xray",
    "your",
];

/// What `phrases` found: the phrases, and how many people's records did not
/// read (each such person is left out).
#[derive(Debug, Default)]
pub struct Phrases {
    pub phrases: BTreeSet<String>,
    pub unread: usize,
}

/// The household's phrases. A person whose index does not read is counted,
/// never named.
pub fn of(folder: &Folder, h: &Household) -> Result<Phrases, CliError> {
    let mut out = Phrases::default();
    let mut add = |s: &str| {
        if let Some(p) = phrase(s) {
            out.phrases.insert(p);
        }
    };
    for p in &h.people {
        add(&p.name);
        p.aliases.iter().for_each(|a| add(a));
    }
    for o in &h.organizations {
        add(&o.name);
        o.aliases.iter().for_each(|a| add(a));
    }
    for s in &h.sources {
        if let Some(n) = &s.organization_name {
            add(n);
        }
    }
    let (mut unread, mut names, mut public) = (0, Vec::new(), BTreeSet::new());
    for p in &h.people {
        match folder.index(p) {
            Ok(idx) => {
                names.extend(of_index(&idx));
                public.extend(coded(&idx));
            }
            Err(_) => unread += 1,
        }
    }
    for n in names.iter().filter(|n| !public.contains(&fold(n))) {
        add(n);
    }
    out.unread = unread;
    Ok(out)
}

/// The names one person's records print: clinicians and practices, the
/// practices and titles of documents, and visits' titles that no code gives.
fn of_index(idx: &PersonIndex) -> Vec<String> {
    let mut out = Vec::new();
    for r in &idx.records {
        for f in NAMED_BY {
            if let Some(s) = r.fields.get(*f).and_then(|v| v.as_str()) {
                out.push(s.to_string());
            }
        }
        // A coded title is a code table's name, which is public.
        if r.kind == "encounter" && r.code.is_none() {
            out.push(r.display.clone());
        }
    }
    for d in &idx.documents {
        out.extend(d.organization.clone());
        out.extend(d.title.clone());
    }
    out
}

/// The names a code gives the person's records (a code table's, public),
/// folded: a document titled as one is left out too.
fn coded(idx: &PersonIndex) -> BTreeSet<String> {
    let records = idx.records.iter().filter(|r| r.code.is_some());
    records.map(|r| fold(&r.display)).collect()
}

fn fold(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// One name as a phrase: its first [`MAX_WORDS`] words, if it has at least
/// [`MIN_CHARS`] letters and digits and a word that is not generic.
pub fn phrase(s: &str) -> Option<String> {
    let words: Vec<&str> = s.split_whitespace().take(MAX_WORDS).collect();
    let cut = words.join(" ");
    let cut = cut.trim_matches(|c: char| !c.is_alphanumeric());
    let chars = cut.chars().filter(|c| c.is_alphanumeric()).count();
    if chars < MIN_CHARS {
        return None;
    }
    let rare = cut.split_whitespace().any(|w| {
        let w: String = w
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_lowercase();
        let w = w.trim_matches('-');
        !w.is_empty() && !w.chars().all(|c| c.is_ascii_digit()) && !GENERIC.contains(&w)
    });
    rare.then(|| cut.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phrase_is_cut_and_generic_ones_are_left_out() {
        assert_eq!(phrase("Office Visit"), None);
        assert_eq!(phrase("Lab Results"), None);
        assert_eq!(phrase("After Visit Summary 2024"), None);
        assert_eq!(
            phrase("Example Pediatrics"),
            Some("Example Pediatrics".into())
        );
        assert_eq!(
            phrase("  Dr. Jo Placeholder, MD "),
            Some("Dr. Jo Placeholder, MD".into())
        );
        assert_eq!(
            phrase("One Two Three Four Five Six Seven Eight"),
            Some("One Two Three Four Five Six".into())
        );
        assert_eq!(phrase("Abby"), None, "fewer than five letters");
        assert_eq!(phrase("A.B.C."), None);
    }
}
