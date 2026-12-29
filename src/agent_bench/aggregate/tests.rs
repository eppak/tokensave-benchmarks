use std::fs;
use std::path::Path;

use super::*;

/// Native and TokenSave trials of one repetition, as (cost, passed).
fn pair(native: (f64, bool), tokensave: (f64, bool)) -> Pair {
    [trial(native), trial(tokensave)]
}

fn trial((cost, passed): (f64, bool)) -> Trial {
    Trial {
        cost,
        passed,
        seconds: 0.0,
    }
}

#[test]
fn each_task_counts_once_whatever_its_number_of_pairs() {
    let one_pair = vec![pair((1.0, true), (2.0, true))];
    let four_pairs = vec![pair((3.0, true), (1.0, false)); 4];

    let totals = totals(&[one_pair, four_pairs]);

    assert_eq!(totals.cost, [4.0, 3.0]);
    assert_eq!(totals.correct, [2.0, 1.0]);
    assert_eq!(totals.cost_ratio(), 0.75);
    assert_eq!(totals.correct_difference(), -1.0);
    assert_eq!(totals.cost_per_correct_ratio(), Some(1.5));
}

#[test]
fn cost_per_correct_answer_is_unknown_without_a_correct_answer() {
    let never_right = vec![pair((1.0, true), (1.0, false))];

    assert_eq!(totals(&[never_right]).cost_per_correct_ratio(), None);
}

/// The numbers of the last `cells` cells of a Markdown row, in order. `−` is the
/// minus sign of the page.
fn numbers(row: &str, cells: usize) -> Vec<f64> {
    let row: Vec<&str> = row.trim_end_matches('|').split('|').collect();
    row[row.len() - cells..]
        .iter()
        .flat_map(|cell| {
            cell.replace('−', "-")
                .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                .filter_map(|word| word.parse().ok())
                .collect::<Vec<f64>>()
        })
        .collect()
}

fn row<'a>(page: &'a str, start: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("the page has no row that starts with {start:?}"))
}

/// A bootstrap bound depends on the random draws, so it may differ by one in the
/// last printed digit. Everything else must be as printed.
fn assert_row(page: &str, generated: &str, start: &str, cells: usize, bootstrap: &[usize]) {
    let printed = numbers(row(page, start), cells);
    let current = numbers(row(generated, start), cells);
    assert_eq!(printed.len(), current.len(), "{start}: {current:?}");
    for (i, (a, b)) in printed.iter().zip(&current).enumerate() {
        let allowed = if bootstrap.contains(&i) { 0.0101 } else { 1e-9 };
        assert!(
            (a - b).abs() <= allowed,
            "{start}: the page has {a}, the records give {b} (number {i} of the row). \
             Page: {printed:?}. Records: {current:?}"
        );
    }
}

#[test]
fn published_page_matches_the_records() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/agent-pilot");
    let report = analyze(&root.join("runs.json"), &root.join("mix.json")).unwrap();
    let generated = report.markdown().unwrap();
    let page = fs::read_to_string(root.join("AGGREGATE.md")).unwrap();

    // Cost in dollars of both setups, then the ratio and its bounds.
    assert_row(&page, &generated, "| **Cost** |", 3, &[3, 4]);
    assert_row(
        &page,
        &generated,
        "| Expected correct answers |",
        3,
        &[5, 6],
    );
    assert_row(
        &page,
        &generated,
        "| **Cost per correct answer** |",
        3,
        &[3, 4],
    );
    assert_row(
        &page,
        &generated,
        "| Agent time, without building the index |",
        3,
        &[],
    );
    for task in &report.tasks {
        assert_row(&page, &generated, &format!("| [`{}`]", task.task), 4, &[]);
    }
    // Ratio and bounds of the cost, then of the cost per correct answer.
    assert_row(&page, &generated, "| All 8 tasks |", 2, &[1, 2, 4, 5]);
    for subset in [
        "| Without `worktree-config`",
        "| Without the 2 caller searches",
    ] {
        assert_row(&page, &generated, subset, 2, &[1, 2, 4, 5]);
    }
    let over_tasks = report.over_tasks.unwrap();
    assert!(
        page.contains(&format!(
            "{:.2} with an interval of\n  {:.2} to {:.2}",
            over_tasks.mean, over_tasks.low, over_tasks.high
        )),
        "the interval over tasks is stale: {over_tasks:?}"
    );
}
