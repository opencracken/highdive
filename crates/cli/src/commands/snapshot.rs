//! `highdive snapshot`: read the focused window through the accessibility API.

use std::{io::Write, process::ExitCode};

use clap::{Args, ValueEnum};

/// Arguments of `highdive snapshot`.
#[derive(Debug, Args)]
pub(crate) struct Request {
    /// Process to read; the frontmost application when omitted.
    #[arg(long)]
    pid: Option<i32>,
    /// Wait this long first, to give you time to bring a window forward.
    #[arg(long, value_name = "MILLISECONDS", default_value_t = 0)]
    after: u32,
    /// How to print the snapshot.
    #[arg(long, value_enum, default_value_t = Format::Prompt)]
    format: Format,
    /// Ask Chrome and Electron applications to expose their web content. This
    /// costs the target application memory and processor time while it is on.
    #[arg(long)]
    web: bool,
    /// Time allowed for reading the window.
    #[arg(long, value_name = "MILLISECONDS", default_value_t = 150)]
    budget: u32,
}

/// How a snapshot is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// The compact text a planner reads.
    Prompt,
    /// The full snapshot as JSON.
    Json,
}

/// Prints a snapshot to `out` and what it cost to standard error.
#[cfg(target_os = "macos")]
pub(crate) fn run(request: &Request, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    use std::{io, time::Duration};

    use highdive_core::{platform::Clock as _, render};
    use highdive_macos::ax::{Accessibility, SnapshotOptions, Subject};
    use highdive_runtime::MonotonicClock;

    let clock = MonotonicClock::start();
    let ready_at = clock
        .now()
        .after(Duration::from_millis(u64::from(request.after)));
    while clock.now() < ready_at {
        std::thread::park_timeout(ready_at.since(clock.now()));
    }

    let options = SnapshotOptions {
        budget: Duration::from_millis(u64::from(request.budget)),
        expose_web_content: request.web,
        ..SnapshotOptions::default()
    };
    let subject = request.pid.map_or(Subject::Frontmost, Subject::Process);
    let mut accessibility = Accessibility::new();
    let snapshot = accessibility.snapshot(subject, &options, &clock)?;

    let tokens = match request.format {
        Format::Prompt => {
            let text = render::render(snapshot);
            out.write_all(text.as_bytes())?;
            render::estimated_tokens(&text)
        }
        Format::Json => {
            serde_json::to_writer_pretty(&mut *out, snapshot)?;
            writeln!(out)?;
            render::estimated_tokens(&serde_json::to_string(snapshot)?)
        }
    };

    let stats = snapshot.stats;
    writeln!(
        io::stderr().lock(),
        "{} elements from {} nodes in {} round trips, {:.1} ms{}; about {tokens} tokens",
        snapshot.elements.len(),
        stats.nodes_visited,
        stats.round_trips,
        Duration::from_micros(stats.elapsed_micros).as_secs_f64() * 1_000.0,
        if stats.truncated.is_some() || stats.unreadable > 0 {
            " (not the whole window)"
        } else {
            ""
        },
    )?;
    Ok(ExitCode::SUCCESS)
}

/// Explains that snapshots need a platform layer this build does not have.
#[cfg(not(target_os = "macos"))]
pub(crate) fn run(_request: &Request, _out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    anyhow::bail!(
        "snapshots need the macOS platform layer; this build has none for {}",
        std::env::consts::OS
    )
}
