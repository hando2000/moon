use agent_symbols::SymbolRef;

use super::*;

const THREE_ERRORS: &str = include_str!("../../test_data/three_errors.txt");
const MACRO_ERROR: &str = include_str!("../../test_data/macro_error.txt");
const TEST_PANIC: &str = include_str!("../../test_data/test_panic.txt");

fn places(failure: &Failure) -> Vec<(&str, u32)> {
    failure
        .sites
        .iter()
        .map(|site| (site.path.as_str(), site.line))
        .collect()
}

#[test]
fn reads_errors_with_their_places_and_notes() {
    let failures = parse_failures(THREE_ERRORS);
    assert_eq!(
        failures
            .iter()
            .map(|failure| (failure.headline.as_str(), places(failure)))
            .collect::<Vec<_>>(),
        [
            ("error[E0308]: mismatched types", vec![("src/lib.rs", 6)]),
            (
                "error[E0369]: cannot multiply `String` by `{integer}`",
                vec![("src/lib.rs", 7)]
            ),
            ("error[E0308]: mismatched types", vec![("src/lib.rs", 14)]),
        ]
    );
    assert_eq!(
        failures[1].notes,
        [
            "note: `String` does not implement `Mul<{integer}>`",
            "note: `String` is defined in another crate"
        ]
    );
}

#[test]
fn an_error_inside_a_macro_shows_the_call_first() {
    let failures = parse_failures(MACRO_ERROR);
    assert_eq!(failures.len(), 1);
    assert_eq!(
        places(&failures[0]),
        [("src/lib.rs", 12), ("src/lib.rs", 3)]
    );
}

#[test]
fn reads_panics_in_both_formats() {
    let failures = parse_failures(TEST_PANIC);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].headline, "panic in `tests::adds`");
    assert_eq!(places(&failures[0]), [("src/lib.rs", 9)]);
    assert_eq!(
        failures[0].notes,
        [
            "assertion `left == right` failed: sum",
            "  left: 2",
            " right: 4"
        ]
    );
    let old = parse_failures("thread 'main' panicked at 'broken', src/main.rs:2:5\nnote: run");
    assert_eq!(old[0].headline, "panic in `main`: broken");
    assert_eq!(places(&old[0]), [("src/main.rs", 2)]);
}

#[test]
fn repeated_errors_colors_and_summaries_do_not_use_up_the_limit() {
    let block = |line: u32| format!("\x1b[1merror\x1b[0m: broken\n --> a.rs:{line}:1\n\n");
    let output = format!(
        "{}{}{}{}{}error: could not compile `a` (lib) due to 4 previous errors\n",
        block(1),
        block(1),
        block(2),
        block(3),
        block(4)
    );
    let failures = parse_failures(&output);
    assert_eq!(
        failures.iter().flat_map(places).collect::<Vec<_>>(),
        [("a.rs", 1), ("a.rs", 2), ("a.rs", 3)]
    );
    assert!(parse_failures("error: could not compile `a`\n").is_empty());
    assert_eq!(
        parse_failures("error: no such command: `chekc`\n")[0].headline,
        "error: no such command: `chekc`"
    );
}

#[test]
fn a_packet_fits_its_budget_and_keeps_the_failing_line() {
    let body = |start: u32| SymbolBody {
        symbol: SymbolRef {
            path: "a.rs".into(),
            name: format!("long{start}"),
            start_line: start,
            end_line: start + 999,
        },
        lines: (start..start + 1000)
            .map(|line| format!("    let đường{line} = {line};"))
            .collect(),
    };
    let located = [500, 2500, 4500]
        .map(|line| {
            let failure = Failure {
                headline: format!("error: {}", "ồ".repeat(1000)),
                sites: vec![Site {
                    path: "a.rs".into(),
                    line,
                    column: 1,
                    text: None,
                }],
                notes: vec!["note: long".repeat(500), "note: short".into()],
                is_panic: false,
            };
            (failure, Some((line, body(line - 400))))
        })
        .to_vec();
    let text = render(&located, MAX_PACKET_TOKENS as usize * BYTES_PER_TOKEN);
    assert!(
        agent_spi::estimate_tokens(&text) <= MAX_PACKET_TOKENS,
        "{}",
        text.len()
    );
    for line in [500, 2500, 4500] {
        assert!(
            text.contains(&format!("{line}:     let đường{line}")),
            "{text}"
        );
    }
    assert!(render(&located, 10).len() <= 10);
}
