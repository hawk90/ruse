//! Known-divergence ratchet shared by the parity comparators (#883).
//!
//! A comparator replays every oracle fixture through ruse and sorts it into verified or divergent. The
//! committed list `tests/parity/<editor>/known-divergences.txt` names the fixtures that are ALLOWED to
//! diverge today. The comparator fails when:
//!
//! - a fixture diverges that is not on the list (a regression, or a new fixture ruse does not match yet;
//!   fix ruse, or list the fixture with a reason),
//! - a listed fixture now verifies (stale entry; delete the line so the gain is locked in),
//! - a listed name is no fixture in the corpus, or is listed twice.
//!
//! So the list can only shrink unless someone edits it in review. File format: one fixture name per line;
//! `#` starts a comment; blank lines are ignored. Each entry is `name # #<issue>: reason`, citing the open
//! issue that fixes it (#1583, `check_issue_refs`), and none is an oracle artifact (#1622,
//! `check_not_artifacts`).

use std::collections::BTreeSet;

/// Parse a known-divergences file body into fixture names, rejecting duplicates.
pub fn parse(body: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let name = line.split('#').next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("line {}: `{name}` is listed twice", i + 1));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

/// The issue number an entry's reason cites: the reason must start with `#<digits>:` (the open issue
/// that fixes the entry). `None` when it does not.
pub fn cited_issue(line: &str) -> Option<u32> {
    let (_, reason) = line.split_once('#')?;
    let digits = reason.trim_start().strip_prefix('#')?;
    let (number, _) = digits.split_once(':')?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// Check that every entry of a known-divergences body cites its open issue as `name # #<issue>: reason`
/// (#1583). Whether the cited issue is still open needs the network; `tools/parity/divergence_issues.py`
/// checks that.
pub fn check_issue_refs(body: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let name = line.split('#').next().unwrap_or("").trim();
        if !name.is_empty() && cited_issue(line).is_none() {
            errors.push(format!(
                "line {}: `{name}` names no issue; write `{name} # #<open issue>: reason`",
                i + 1
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Check that no entry of a known-divergences body is an oracle artifact (#1622): an entry whose reason
/// calls it one. The list holds ruse's divergences only; an answer the oracle gives only because of how it
/// feeds the keys is fixed in the oracle (`"feed": "typed"`, `tools/parity/oracle.py`), whose `--selftest`
/// also fails on a listed fixture whose typed answer differs.
pub fn check_not_artifacts(body: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let (name, reason) = line.split_once('#').unwrap_or((line, ""));
        let name = name.trim();
        if !name.is_empty() && reason.to_ascii_lowercase().contains("artifact") {
            errors.push(format!(
                "line {}: `{name}` is an oracle artifact, not a divergence; type its fixture's keys \
                 (`\"feed\": \"typed\"` in tools/parity/fixtures/nvim) and delete the line",
                i + 1
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Check one comparator run against the allowed list. `fixtures` is every fixture name in the corpus,
/// `divergent` the ones that diverged in this run. Returns every violation, one per line.
pub fn check(allowed: &[String], fixtures: &[&str], divergent: &[String]) -> Result<(), String> {
    let all: BTreeSet<&str> = fixtures.iter().copied().collect();
    let allowed_set: BTreeSet<&str> = allowed.iter().map(String::as_str).collect();
    let divergent_set: BTreeSet<&str> = divergent.iter().map(String::as_str).collect();

    let mut errors = Vec::new();
    for name in &divergent_set {
        if !allowed_set.contains(name) {
            errors.push(format!(
                "NEW DIVERGENCE `{name}`: ruse no longer matches the oracle (fix it, or list it with a reason)"
            ));
        }
    }
    for name in &allowed_set {
        if !all.contains(name) {
            errors.push(format!(
                "UNKNOWN ENTRY `{name}`: no fixture by that name in the corpus"
            ));
        } else if !divergent_set.contains(name) {
            errors.push(format!(
                "STALE ENTRY `{name}`: the fixture now verifies; delete its line to lock in the gain"
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Read the list at `path` and check the run, panicking with every violation.
pub fn enforce(path: &str, fixtures: &[&str], divergent: &[String]) {
    let body = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read known-divergence list {path}: {e}"));
    let allowed = parse(&body).unwrap_or_else(|e| panic!("{path}: {e}"));
    if let Err(e) = check_issue_refs(&body) {
        panic!("{path}: every entry names its open issue (#1583):\n{e}");
    }
    if let Err(e) = check_not_artifacts(&body) {
        panic!("{path}: an oracle artifact is not a divergence (#1622):\n{e}");
    }
    if let Err(e) = check(&allowed, fixtures, divergent) {
        panic!("parity ratchet failed against {path}:\n{e}");
    }
}
