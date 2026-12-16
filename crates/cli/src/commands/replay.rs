//! `highdive replay`: where the time went in a recorded session.

use std::{io::Write, path::Path, process::ExitCode, time::Duration};

use highdive_core::latency::{self, Response, UtteranceLatency};
use highdive_proto::TraceEntry;
use highdive_runtime::read_trace;

/// Widest utterance shown before it is cut, in characters.
const TEXT_WIDTH: usize = 32;

/// Fewest utterances for which the slowest is not simply the 95th percentile.
/// With fewer, the nearest-rank 95th percentile is the slowest value, and
/// calling it a percentile would claim more than so few samples show.
const PERCENTILE_SAMPLES: usize = 20;

/// Prints one row per utterance in the trace, then the median and the tail.
pub(crate) fn run(trace: &Path, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    write_trace_report(&read_trace(trace)?, out)?;
    Ok(ExitCode::SUCCESS)
}

/// Writes the latency table for a trace, after a warning if entries are
/// missing from it.
pub(crate) fn write_trace_report(
    entries: &[TraceEntry],
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let missing = latency::missing(entries);
    if missing > 0 {
        writeln!(
            out,
            "warning: {missing} entries are missing from this trace, because its writer fell \
             behind while recording. Timings next to a gap may be wrong. To measure, record \
             the session again with less running on the machine."
        )?;
        writeln!(out)?;
    }
    write_report(&latency::utterances(entries), out)
}

/// Writes the latency table for `rows`.
pub(crate) fn write_report(rows: &[UtteranceLatency], out: &mut dyn Write) -> anyhow::Result<()> {
    if rows.is_empty() {
        writeln!(out, "no utterances in this trace")?;
        return Ok(());
    }
    writeln!(
        out,
        "{:<TEXT_WIDTH$}  {:>10}  {:>10}  {:>10}  {:>10}  {:>10}  {:>14}  {:>10}  {:>15}  response",
        "utterance",
        "speaking",
        "endpoint",
        "transcribe",
        "reaction",
        "planner",
        "from last word",
        "done",
        "from first word"
    )?;
    for row in rows {
        let text: String = row.text.chars().take(TEXT_WIDTH).collect();
        writeln!(
            out,
            "{text:<TEXT_WIDTH$}  {:>10}  {:>10}  {:>10}  {:>10}  {:>10}  {:>14}  {:>10}  {:>15}  {}",
            millis(Some(row.speaking)),
            millis(Some(row.endpoint_wait)),
            millis(Some(row.transcription)),
            millis(row.reaction),
            millis(row.planning),
            millis(row.speech_to_action),
            millis(row.done),
            millis(row.first_word_to_action),
            match row.response {
                Response::Reflex => "reflex",
                Response::Planned => "planner",
                Response::None => "none",
            }
        )?;
    }

    let speaking: Vec<_> = rows.iter().map(|row| row.speaking).collect();
    let endpoint: Vec<_> = rows.iter().map(|row| row.endpoint_wait).collect();
    let transcription: Vec<_> = rows.iter().map(|row| row.transcription).collect();
    let reaction: Vec<_> = rows.iter().filter_map(|row| row.reaction).collect();
    let planning: Vec<_> = rows.iter().filter_map(|row| row.planning).collect();
    let from_last: Vec<_> = rows.iter().filter_map(|row| row.speech_to_action).collect();
    let done: Vec<_> = rows.iter().filter_map(|row| row.done).collect();
    let from_first: Vec<_> = rows
        .iter()
        .filter_map(|row| row.first_word_to_action)
        .collect();
    let columns = [
        &speaking,
        &endpoint,
        &transcription,
        &reaction,
        &planning,
        &from_last,
        &done,
        &from_first,
    ];
    let tail = if rows.len() < PERCENTILE_SAMPLES {
        "slowest"
    } else {
        "95th percentile"
    };
    writeln!(out)?;
    writeln!(
        out,
        "summary of {} utterance{}",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    )?;
    let median = columns.map(|column| latency::median(column));
    let slowest = columns.map(|column| latency::percentile(column, 95));
    for (label, values) in [("median", median), (tail, slowest)] {
        let [
            speaking,
            endpoint,
            transcription,
            reaction,
            planning,
            from_last,
            done,
            from_first,
        ] = values;
        writeln!(
            out,
            "{label:<TEXT_WIDTH$}  {:>10}  {:>10}  {:>10}  {:>10}  {:>10}  {:>14}  {:>10}  {:>15}",
            millis(speaking),
            millis(endpoint),
            millis(transcription),
            millis(reaction),
            millis(planning),
            millis(from_last),
            millis(done),
            millis(from_first),
        )?;
    }
    Ok(())
}

/// A duration as milliseconds with one decimal, or a dash when there is none.
fn millis(duration: Option<Duration>) -> String {
    duration.map_or_else(
        || "-".to_owned(),
        |duration| format!("{:.1} ms", duration.as_secs_f64() * 1_000.0),
    )
}

#[cfg(test)]
mod tests {
    use highdive_proto::{Event, Nanos, Record, UtteranceTiming};

    use super::*;

    fn row(text: &str, total: Option<u64>, response: Response) -> UtteranceLatency {
        UtteranceLatency {
            text: text.to_owned(),
            speaking: Duration::from_millis(600),
            endpoint_wait: Duration::from_millis(300),
            transcription: Duration::from_micros(80_500),
            reaction: total.map(|_| Duration::from_millis(6)),
            planning: (response == Response::Planned).then_some(Duration::from_millis(240)),
            speech_to_action: total.map(Duration::from_millis),
            done: total.map(|total| Duration::from_millis(total + 20)),
            first_word_to_action: total.map(|total| Duration::from_millis(total + 600)),
            response,
        }
    }

    fn report(rows: &[UtteranceLatency]) -> String {
        let mut out = Vec::new();
        write_report(rows, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn prints_a_row_per_utterance_and_a_summary() {
        let text = report(&[
            row("scroll down", Some(386), Response::Reflex),
            row("book a flight", Some(410), Response::Planned),
            row("mumble", None, Response::None),
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 8, "{text}");
        assert!(lines[0].contains("from last word        done"), "{text}");
        assert!(lines[1].starts_with("scroll down"), "{text}");
        assert!(
            lines[1].ends_with("386.0 ms    406.0 ms         986.0 ms  reflex"),
            "{text}"
        );
        assert!(lines[1].contains("80.5 ms"), "{text}");
        assert!(
            lines[3].contains(" - "),
            "an utterance with no response shows dashes: {text}"
        );
        assert!(
            lines[2].contains("240.0 ms"),
            "the planner's share of a planned request: {text}"
        );
        assert_eq!(lines[5], "summary of 3 utterances", "{text}");
        assert!(lines[6].starts_with("median"), "{text}");
        assert!(lines[7].starts_with("slowest"), "{text}");
        assert!(
            lines[7].ends_with("410.0 ms    430.0 ms        1010.0 ms"),
            "{text}"
        );
    }

    #[test]
    fn the_median_of_an_even_number_of_utterances_is_the_slower_middle_one() {
        let text = report(&[
            row("scroll down", Some(386), Response::Reflex),
            row("copy", Some(410), Response::Reflex),
        ]);
        let median = text
            .lines()
            .find(|line| line.starts_with("median"))
            .unwrap();
        assert!(
            median.ends_with("410.0 ms    430.0 ms        1010.0 ms"),
            "{text}"
        );
    }

    #[test]
    fn the_tail_is_called_a_percentile_only_from_twenty_utterances() {
        let rows: Vec<_> = (1..=20)
            .map(|total| row("copy", Some(total), Response::Reflex))
            .collect();
        let tail = |text: &str| text.lines().last().unwrap_or_default().to_owned();

        let nineteen = report(&rows[..19]);
        assert!(tail(&nineteen).starts_with("slowest"), "{nineteen}");
        assert!(nineteen.contains("summary of 19 utterances"), "{nineteen}");

        let twenty = report(&rows);
        assert!(tail(&twenty).starts_with("95th percentile"), "{twenty}");
        assert!(twenty.contains("summary of 20 utterances"), "{twenty}");
    }

    #[test]
    fn a_trace_with_a_gap_in_its_numbers_is_reported_as_incomplete() {
        let timing = UtteranceTiming {
            speech_started: Nanos::from_millis(100),
            speech_ended: Nanos::from_millis(900),
            endpointed: Nanos::from_millis(1_060),
            transcribed: Nanos::from_millis(1_080),
        };
        let entry = |seq| TraceEntry {
            seq,
            at: Nanos::from_millis(1_100),
            record: Record::Event(Event::Utterance {
                text: "copy".to_owned(),
                timing,
            }),
        };
        let written = |entries: &[TraceEntry]| {
            let mut out = Vec::new();
            write_trace_report(entries, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };

        let whole = written(&[entry(0), entry(1)]);
        assert!(!whole.contains("missing"), "{whole}");

        let gapped = written(&[entry(0), entry(4)]);
        assert!(
            gapped.starts_with("warning: 3 entries are missing from this trace"),
            "{gapped}"
        );
        assert!(
            gapped.contains("Timings next to a gap may be wrong"),
            "{gapped}"
        );
        assert!(gapped.contains("summary of 2 utterances"), "{gapped}");
    }

    #[test]
    fn long_utterances_are_cut_to_keep_the_columns_aligned() {
        let long = "q".repeat(TEXT_WIDTH * 2);
        let text = report(&[row(&long, Some(1), Response::Reflex)]);
        let first = text.lines().nth(1).unwrap();
        assert_eq!(first.matches('q').count(), TEXT_WIDTH);
    }

    #[test]
    fn an_empty_trace_says_so() {
        assert_eq!(report(&[]), "no utterances in this trace\n");
    }

    #[test]
    fn a_missing_trace_is_an_error_naming_the_file() {
        let error = run(Path::new("/nonexistent/trace.jsonl"), &mut Vec::new()).unwrap_err();
        assert!(
            error.to_string().contains("/nonexistent/trace.jsonl"),
            "{error}"
        );
    }
}
