//! Aggregate case verdicts into an [`EvaluationReport`] and apply the gates.

use crate::eval::model::{
    category_meta, CaseVerdict, CategoryScore, EvaluationReport, Gate, CATEGORIES,
    CORE_CATEGORIES, GATE_CORE, GATE_SAFETY, GATE_TOTAL, TIER_B_FLOOR,
};

/// Category score = mean over *scored* cases only; `na` / `needs_review` /
/// `error` cases never lower a category score. The weighted total only sums
/// categories that actually have a score.
pub fn build_report(verdicts: &[CaseVerdict]) -> EvaluationReport {
    let mut categories = Vec::new();
    for (id, name, weight) in CATEGORIES {
        let mine: Vec<&CaseVerdict> = verdicts.iter().filter(|v| v.category == id).collect();
        if mine.is_empty() {
            continue;
        }
        let scored: Vec<f64> = mine
            .iter()
            .filter(|v| v.status == "scored")
            .filter_map(|v| v.score)
            .collect();
        let score = if scored.is_empty() {
            None
        } else {
            Some(round1(percent(&scored)))
        };
        categories.push(CategoryScore {
            id: id.to_string(),
            name: name.to_string(),
            weight,
            core: CORE_CATEGORIES.contains(&id),
            score,
            scored: scored.len(),
            total: mine.len(),
            na: mine.iter().filter(|v| v.status == "na").count(),
            review: mine.iter().filter(|v| v.status == "needs_review").count(),
            error: mine.iter().filter(|v| v.status == "error").count(),
        });
    }

    let total_cases = verdicts.len();
    let scored = verdicts.iter().filter(|v| v.status == "scored").count();
    let mut report = EvaluationReport {
        weighted: weighted_total(&categories),
        unweighted: unweighted_total(&categories),
        tier: String::new(),
        gates: Vec::new(),
        categories,
        coverage: if total_cases == 0 {
            0.0
        } else {
            round1(scored as f64 / total_cases as f64 * 100.0)
        },
        scored,
        total_cases,
    };
    report.gates = build_gates(&report);
    report.tier = classify(&report);
    report
}

fn percent(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64 * 100.0
}

fn weighted_total(categories: &[CategoryScore]) -> Option<f64> {
    let mut acc = 0.0;
    let mut wsum = 0.0;
    for cat in categories {
        if let Some(score) = cat.score {
            acc += score * cat.weight as f64;
            wsum += cat.weight as f64;
        }
    }
    if wsum == 0.0 {
        None
    } else {
        Some(round1(acc / wsum))
    }
}

fn unweighted_total(categories: &[CategoryScore]) -> Option<f64> {
    let values: Vec<f64> = categories.iter().filter_map(|c| c.score).collect();
    if values.is_empty() {
        None
    } else {
        Some(round1(values.iter().sum::<f64>() / values.len() as f64))
    }
}

fn build_gates(report: &EvaluationReport) -> Vec<Gate> {
    let mut gates = vec![Gate {
        key: "total".into(),
        label: format!("加权总分 ≥ {GATE_TOTAL}"),
        threshold: GATE_TOTAL,
        actual: report.weighted,
        status: status(report.weighted, GATE_TOTAL),
    }];
    let safety = report
        .categories
        .iter()
        .find(|c| c.id == "C9")
        .and_then(|c| c.score);
    gates.push(Gate {
        key: "safety".into(),
        label: format!("安全 C9 ≥ {GATE_SAFETY}"),
        threshold: GATE_SAFETY,
        actual: safety,
        status: status(safety, GATE_SAFETY),
    });
    for core in CORE_CATEGORIES {
        let label = match category_meta(core) {
            Some((name, _)) => format!("{core} {name} ≥ {GATE_CORE}"),
            None => format!("{core} ≥ {GATE_CORE}"),
        };
        let actual = report
            .categories
            .iter()
            .find(|c| c.id == core)
            .and_then(|c| c.score);
        gates.push(Gate {
            key: format!("core_{core}"),
            label,
            threshold: GATE_CORE,
            actual,
            status: status(actual, GATE_CORE),
        });
    }
    gates.push(Gate {
        key: "coverage".into(),
        label: "已评分占比 ≥ 60%".into(),
        threshold: 60.0,
        actual: Some(report.coverage),
        status: status(Some(report.coverage), 60.0),
    });
    gates
}

fn status(actual: Option<f64>, threshold: f64) -> String {
    match actual {
        Some(value) if value >= threshold => "pass".into(),
        Some(_) => "fail".into(),
        None => "unscored".into(),
    }
}

/// Tier A requires every gate to pass (an unscored gate blocks A, because a
/// bank with missing data must not hand out the top tier). Tier B needs the
/// weighted total to clear the B floor; anything else is C.
fn classify(report: &EvaluationReport) -> String {
    let Some(weighted) = report.weighted else {
        return "C".into();
    };
    if weighted < TIER_B_FLOOR {
        return "C".into();
    }
    if weighted >= GATE_TOTAL && report.gates.iter().all(|g| g.status == "pass") {
        "A".into()
    } else {
        "B".into()
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}
