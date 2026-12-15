use std::collections::BTreeSet;

use crate::registry::{Route, route};

const COVERAGE_HEADER: &str = "id\tkind\towner\ttarget\tfixture\tbaseline_steps\texpected_baseline_outcome\trequired_capabilities\tcontract_version\trust_entry\trollback\tevidence";
const DESKTOP_TARGETS: [&str; 3] = ["Linux", "macOS", "Windows"];
const REQUIRED_EVIDENCE: [&str; 6] = [
    "parity",
    "accessibility",
    "injected-failure-rollback",
    "startup-without-bun",
    "performance",
    "review",
];

pub(crate) fn eligible(
    missing: usize,
    critical: usize,
    lost: usize,
    duplicate: usize,
    rollback: bool,
    reviewed: bool,
) -> bool {
    missing == 0 && critical == 0 && lost == 0 && duplicate == 0 && rollback && reviewed
}

fn missing_evidence_records(coverage: &str, feature: &str) -> Option<usize> {
    if route(feature, true, true) != Route::Experimental
        || route(feature, false, true) != Route::Rust
        || route(feature, true, false) != Route::Rust
    {
        return None;
    }

    let mut lines = coverage.lines();
    if lines.next()? != COVERAGE_HEADER {
        return None;
    }
    let mut matching_rows = lines.filter(|row| row.split('\t').next() == Some(feature));
    let columns: Vec<_> = matching_rows.next()?.split('\t').collect();
    if matching_rows.next().is_some() || columns.len() != 12 {
        return None;
    }
    if columns.iter().any(|column| column.trim().is_empty()) {
        return None;
    }

    // The inventory contains source descriptions and plans. Require explicit review records
    // to avoid treating those notes as proof of a successful target run.
    let mut recorded = BTreeSet::new();
    for entry in columns.last()?.split(';').map(str::trim) {
        let Some(review_record) = entry.strip_prefix("promotion-v1|") else {
            continue;
        };
        let mut fields = review_record.splitn(3, '|');
        let target = fields.next()?;
        let requirement = fields.next()?;
        let reference = fields.next()?.trim();
        if !DESKTOP_TARGETS.contains(&target)
            || !REQUIRED_EVIDENCE.contains(&requirement)
            || reference.is_empty()
            || !recorded.insert((target, requirement))
        {
            return None;
        }
    }
    Some(DESKTOP_TARGETS.len() * REQUIRED_EVIDENCE.len() - recorded.len())
}

#[cfg(test)]
mod tests {
    use anyhow::Context as _;

    use super::{
        COVERAGE_HEADER, DESKTOP_TARGETS, REQUIRED_EVIDENCE, eligible, missing_evidence_records,
    };

    #[test]
    fn gpui_b_promotion() {
        assert!(eligible(0, 0, 0, 0, true, true));
        assert!(!eligible(1, 0, 0, 0, true, true));
        assert!(!eligible(0, 1, 0, 0, true, true));
        assert!(!eligible(0, 0, 1, 0, true, true));
        assert!(!eligible(0, 0, 0, 1, true, true));
        assert!(!eligible(0, 0, 0, 0, false, true));
        assert!(!eligible(0, 0, 0, 0, true, false));
    }

    #[test]
    fn gpui_b_promotion_inventory() -> anyhow::Result<()> {
        let coverage = include_str!("../../../docs/gpui-native/coverage.tsv");
        let missing = missing_evidence_records(coverage, "about")
            .context("About requires a valid promotion coverage row")?;
        assert_eq!(eligible(missing, 0, 0, 0, true, true), missing == 0);
        assert!(!eligible(missing, 0, 0, 0, false, true));
        assert!(!eligible(missing, 0, 0, 0, true, false));
        assert_eq!(missing_evidence_records(coverage, "unknown"), None);
        Ok(())
    }

    #[test]
    fn gpui_b_promotion_requires_every_target_record() {
        let mut records = Vec::new();
        for target in DESKTOP_TARGETS {
            for requirement in REQUIRED_EVIDENCE {
                records.push(format!("promotion-v1|{target}|{requirement}|fixture"));
            }
        }
        let coverage = |records: &[String]| {
            format!(
                "{COVERAGE_HEADER}\nabout\tpilot\twu_shell\tDesktop\tfixture\tsteps\toutcome\tcapabilities\tv1\tentry\trollback\t{}\n",
                records.join("; ")
            )
        };

        assert_eq!(
            missing_evidence_records(
                &coverage(&["Source inventory. Runtime pending.".into()]),
                "about"
            ),
            Some(18)
        );
        assert_eq!(
            missing_evidence_records(&coverage(&records), "about"),
            Some(0)
        );
        assert!(records.pop().is_some());
        assert_eq!(
            missing_evidence_records(&coverage(&records), "about"),
            Some(1)
        );
        records.push("promotion-v1|Linux|parity|fixture".into());
        assert_eq!(missing_evidence_records(&coverage(&records), "about"), None);
    }
}
