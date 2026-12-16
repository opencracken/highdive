//! `highdive doctor`: one read-only health check.

use std::{io::Write, path::PathBuf, process::ExitCode, time::Duration};

use clap::Args;
use highdive_core::tier::{DeviceProfile, Tier};
use highdive_speech::SpeechModel;

/// Arguments of `highdive doctor`.
#[derive(Debug, Args)]
pub(crate) struct Request {
    /// Directory holding the speech models.
    #[arg(long, value_name = "DIRECTORY", default_value = "models")]
    models: PathBuf,
}

/// One permission the operating system gates.
struct Permission {
    name: &'static str,
    granted: bool,
    /// Whether live sessions are impossible without it.
    required: bool,
    purpose: &'static str,
}

/// What a short listen on the default microphone showed.
struct Microphone {
    name: String,
    sample_rate: u32,
    channels: u16,
    /// How long the check listened, from when the device had started.
    listened: Duration,
    /// How long starting the device took.
    start: Duration,
    /// How long after the request to start the device its first audio
    /// arrived. Includes `start`.
    first_audio: Option<Duration>,
    /// Audio that arrived during the check.
    received: Duration,
    /// The loudest sample, as a fraction of full scale.
    peak: f32,
    /// Audio thrown away because it was not read in time.
    dropped: Duration,
    /// Times the audio system reported that it could not keep up with the device.
    overloads: u64,
}

impl Microphone {
    /// Whether audio arrived at the speed it was captured. Starting the
    /// device takes a moment, so a little less than the whole check is normal.
    fn in_real_time(&self) -> bool {
        self.dropped.is_zero() && self.received.as_secs_f64() >= 0.6 * self.listened.as_secs_f64()
    }

    /// Whether anything other than digital silence arrived. A working
    /// microphone always carries some noise; exact zeros mean the audio never
    /// came from one.
    fn has_signal(&self) -> bool {
        self.peak > 0.0
    }
}

/// What `doctor` found on a machine with a platform layer.
struct Machine {
    profile: DeviceProfile,
    permissions: Vec<Permission>,
    /// Characters the keyboard layout in use can type with one key.
    mapped_characters: usize,
    microphone: Result<Microphone, String>,
}

/// Everything `doctor` reports.
struct Report {
    machine: Option<Machine>,
    /// Why the speech models cannot be used, if they cannot.
    missing_model: Option<String>,
}

/// Prints what is in place for a voice session and what is not.
///
/// Fails when something a live session requires is missing, so scripts can
/// gate on it.
pub(crate) fn run(request: &Request, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let report = Report {
        machine: machine()?,
        missing_model: SpeechModel::in_directory(&request.models)
            .err()
            .map(|error| error.to_string()),
    };
    render(&report, out)?;
    Ok(if ready(&report) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn ready(report: &Report) -> bool {
    let machine_ready = report.machine.as_ref().is_some_and(|machine| {
        let permitted = machine
            .permissions
            .iter()
            .all(|permission| permission.granted || !permission.required);
        let hearing = machine
            .microphone
            .as_ref()
            .is_ok_and(|microphone| microphone.in_real_time() && microphone.has_signal());
        permitted && hearing
    });
    machine_ready && report.missing_model.is_none()
}

/// Must run on the main thread, where the keyboard layout can be read.
#[cfg(target_os = "macos")]
fn machine() -> anyhow::Result<Option<Machine>> {
    use highdive_macos::{device, input::Synthesizer, permission};

    Ok(Some(Machine {
        profile: device::profile()?,
        permissions: vec![
            Permission {
                name: "accessibility",
                granted: permission::accessibility_granted(),
                required: true,
                purpose: "read windows and act on them",
            },
            Permission {
                name: "input monitoring",
                granted: permission::input_monitoring_granted(),
                required: true,
                purpose: "notice when you take over, and stop on Escape twice",
            },
            Permission {
                name: "screen recording",
                granted: permission::screen_capture_granted(),
                required: false,
                purpose: "see applications that expose no accessibility tree",
            },
        ],
        mapped_characters: Synthesizer::new()?.mapped_characters(),
        microphone: microphone().map_err(|error| error.to_string()),
    }))
}

#[cfg(not(target_os = "macos"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the signature matches the platform that can fail"
)]
fn machine() -> anyhow::Result<Option<Machine>> {
    Ok(None)
}

/// Listens to the default microphone for a moment and measures what arrives.
#[cfg(target_os = "macos")]
fn microphone() -> Result<Microphone, highdive_speech::SpeechError> {
    use highdive_core::platform::Clock as _;
    use highdive_runtime::MonotonicClock;
    use highdive_speech::{AudioSource as _, Read};

    const LISTEN: Duration = Duration::from_millis(1_500);

    let clock = MonotonicClock::start();
    let mut source = highdive_speech::Microphone::open(std::thread::current())?;
    let rate = u64::from(source.sample_rate().max(1));
    let audio = |samples: u64| Duration::from_micros(samples.saturating_mul(1_000_000) / rate);

    let asked = clock.now();
    source.set_active(true)?;
    let started = clock.now();
    let until = started.after(LISTEN);
    let (mut buffer, mut samples, mut peak, mut first_audio) = (Vec::new(), 0_u64, 0.0_f32, None);
    loop {
        let now = clock.now();
        if now >= until {
            break;
        }
        buffer.clear();
        match source.read(&mut buffer)? {
            Read::Samples => {
                first_audio.get_or_insert(clock.now().since(asked));
                samples = samples.saturating_add(u64::try_from(buffer.len()).unwrap_or(u64::MAX));
                peak = buffer
                    .iter()
                    .fold(peak, |peak, sample| peak.max(sample.abs()));
            }
            Read::Pending => std::thread::park_timeout(until.since(now)),
            // Only the amount of audio matters here, not whether it is continuous.
            Read::Gap => {}
            Read::Ended => break,
        }
    }
    let listened = clock.now().since(started);
    source.set_active(false)?;

    Ok(Microphone {
        name: source.name().to_owned(),
        sample_rate: source.sample_rate(),
        channels: source.channels(),
        listened,
        start: started.since(asked),
        first_audio,
        received: audio(samples),
        peak,
        dropped: audio(source.dropped()),
        overloads: source.overloads(),
    })
}

fn render(report: &Report, out: &mut dyn Write) -> anyhow::Result<()> {
    const GIBIBYTE: u64 = 1 << 30;

    writeln!(out, "highdive {}", env!("CARGO_PKG_VERSION"))?;
    writeln!(out)?;

    match &report.missing_model {
        None => writeln!(out, "speech      models found")?,
        Some(problem) => writeln!(out, "speech      MISSING: {problem}")?,
    }

    let Some(machine) = &report.machine else {
        writeln!(
            out,
            "platform    none for {} in this build: `parse`, `reflex`, `replay`, `transcribe` and \
             `listen --recording` work here; snapshots, live actions and the microphone need macOS",
            std::env::consts::OS
        )?;
        return Ok(());
    };

    render_microphone(&machine.microphone, out)?;

    let tier = Tier::for_device(machine.profile);
    let budgets = tier.budgets();
    writeln!(
        out,
        "device      {} GB memory, {} performance and {} efficiency cores",
        machine.profile.memory_bytes / GIBIBYTE,
        machine.profile.performance_cores,
        machine.profile.efficiency_cores
    )?;
    writeln!(
        out,
        "tier        {}: speech model up to {} MB, {}, {}",
        tier.name(),
        budgets.speech_model_megabytes,
        match budgets.capture_frames_per_second {
            0 => "screen frames on demand only".to_owned(),
            rate => format!("screen stream up to {rate} frames a second"),
        },
        if budgets.local_vision {
            "local vision model allowed"
        } else {
            "no local vision model"
        }
    )?;
    match machine.mapped_characters {
        0 => writeln!(
            out,
            "keyboard    LAYOUT UNREADABLE: shortcuts on character keys will fail; typing text still works"
        )?,
        count => writeln!(
            out,
            "keyboard    layout read, {count} characters on single keys"
        )?,
    }
    writeln!(out)?;

    writeln!(out, "permissions")?;
    for permission in &machine.permissions {
        let status = match (permission.granted, permission.required) {
            (true, _) => "granted",
            (false, true) => "MISSING",
            (false, false) => "missing",
        };
        let kind = if permission.required {
            "required"
        } else {
            "optional"
        };
        writeln!(
            out,
            "  {:<17} {status:<8} {kind}: {}",
            permission.name, permission.purpose
        )?;
    }
    if machine
        .permissions
        .iter()
        .any(|permission| !permission.granted)
    {
        writeln!(out)?;
        writeln!(
            out,
            "To grant one: System Settings > Privacy & Security > the permission's name, then \
             switch on the application you run highdive from (your terminal)."
        )?;
    }
    Ok(())
}

fn render_microphone(
    microphone: &Result<Microphone, String>,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let microphone = match microphone {
        Ok(microphone) => microphone,
        Err(problem) => {
            writeln!(out, "microphone  UNAVAILABLE: {problem}")?;
            return Ok(());
        }
    };
    let millis = |duration: Duration| duration.as_secs_f64() * 1_000.0;
    write!(
        out,
        "microphone  {}, {} Hz, {} channel{}: ",
        microphone.name,
        microphone.sample_rate,
        microphone.channels,
        if microphone.channels == 1 { "" } else { "s" }
    )?;
    if !microphone.in_real_time() {
        writeln!(
            out,
            "NOT KEEPING UP: {:.0} ms of audio arrived in {:.0} ms and {:.0} ms was dropped",
            millis(microphone.received),
            millis(microphone.listened),
            millis(microphone.dropped)
        )?;
    } else if !microphone.has_signal() {
        writeln!(
            out,
            "SILENT: only zeros arrived, which a working microphone never sends. macOS has most \
             likely not allowed this application to use it: System Settings > Privacy & Security > \
             Microphone, then switch on the application you run highdive from"
        )?;
    } else {
        write!(
            out,
            "audio arriving in real time, started in {:.0} ms, first audio {:.0} ms after asking, \
             loudest sound {:.0} dB below full scale",
            millis(microphone.start),
            microphone.first_audio.map_or(0.0, millis),
            -20.0 * f64::from(microphone.peak).log10()
        )?;
        match microphone.overloads {
            0 => writeln!(out)?,
            1 => writeln!(out, "; 1 overload")?,
            count => writeln!(out, "; {count} overloads")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(report: &Report) -> String {
        let mut out = Vec::new();
        render(report, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn permission(name: &'static str, granted: bool, required: bool) -> Permission {
        Permission {
            name,
            granted,
            required,
            purpose: "for a test",
        }
    }

    fn working_microphone() -> Microphone {
        Microphone {
            name: "Test Microphone".to_owned(),
            sample_rate: 48_000,
            channels: 1,
            listened: Duration::from_millis(1_500),
            start: Duration::from_millis(85),
            first_audio: Some(Duration::from_millis(120)),
            received: Duration::from_millis(1_370),
            peak: 0.01,
            dropped: Duration::ZERO,
            overloads: 0,
        }
    }

    fn machine(permissions: Vec<Permission>, microphone: Result<Microphone, String>) -> Report {
        let profile = DeviceProfile {
            memory_bytes: 8 << 30,
            performance_cores: 4,
            efficiency_cores: 4,
        };
        Report {
            machine: Some(Machine {
                profile,
                permissions,
                mapped_characters: 47,
                microphone,
            }),
            missing_model: None,
        }
    }

    #[test]
    fn shows_the_device_its_tier_and_each_permission() {
        let report = machine(
            vec![
                permission("accessibility", false, true),
                permission("screen recording", true, false),
            ],
            Ok(working_microphone()),
        );
        let text = rendered(&report);
        assert!(
            text.contains("device      8 GB memory, 4 performance and 4 efficiency cores"),
            "{text}"
        );
        assert!(
            text.contains("tier        lean: speech model up to 250 MB"),
            "{text}"
        );
        assert!(
            text.contains("keyboard    layout read, 47 characters on single keys"),
            "{text}"
        );
        assert!(
            text.contains("accessibility     MISSING  required"),
            "{text}"
        );
        assert!(
            text.contains("screen recording  granted  optional"),
            "{text}"
        );
        assert!(text.contains("To grant one:"), "{text}");
        assert!(!ready(&report), "a required permission is missing");
    }

    #[test]
    fn is_ready_when_everything_required_is_in_place() {
        let report = machine(
            vec![
                permission("accessibility", true, true),
                permission("screen recording", false, false),
            ],
            Ok(working_microphone()),
        );
        let text = rendered(&report);
        assert!(ready(&report), "{text}");
        assert!(text.contains("speech      models found"), "{text}");
        assert!(
            text.contains(
                "microphone  Test Microphone, 48000 Hz, 1 channel: audio arriving in real time, \
                 started in 85 ms, first audio 120 ms after asking, loudest sound 40 dB below full scale\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn overloads_are_reported_when_there_were_any() {
        let overloaded = Microphone {
            overloads: 2,
            ..working_microphone()
        };
        let text = rendered(&machine(Vec::new(), Ok(overloaded)));
        assert!(text.contains("below full scale; 2 overloads\n"), "{text}");
    }

    #[test]
    fn a_microphone_that_sends_only_zeros_is_called_silent_with_the_way_to_fix_it() {
        let silent = Microphone {
            peak: 0.0,
            ..working_microphone()
        };
        let report = machine(vec![permission("accessibility", true, true)], Ok(silent));
        let text = rendered(&report);
        assert!(text.contains("SILENT: only zeros arrived"), "{text}");
        assert!(text.contains("Privacy & Security > Microphone"), "{text}");
        assert!(!ready(&report));
    }

    #[test]
    fn a_microphone_that_loses_audio_is_not_keeping_up() {
        let behind = Microphone {
            dropped: Duration::from_millis(200),
            ..working_microphone()
        };
        let report = machine(Vec::new(), Ok(behind));
        assert!(rendered(&report).contains("NOT KEEPING UP"));
        assert!(!ready(&report));

        let stalled = Microphone {
            received: Duration::from_millis(300),
            ..working_microphone()
        };
        assert!(!ready(&machine(Vec::new(), Ok(stalled))));
    }

    #[test]
    fn a_microphone_that_cannot_be_opened_says_why() {
        let report = machine(
            Vec::new(),
            Err("no audio input device is available".to_owned()),
        );
        assert!(
            rendered(&report)
                .contains("microphone  UNAVAILABLE: no audio input device is available")
        );
        assert!(!ready(&report));
    }

    #[test]
    fn a_missing_model_is_named_and_makes_the_machine_not_ready() {
        let mut report = machine(
            vec![permission("accessibility", true, true)],
            Ok(working_microphone()),
        );
        report.missing_model =
            Some("speech model file not found: models/silero_vad.onnx".to_owned());
        assert!(rendered(&report).contains("speech      MISSING: speech model file not found"));
        assert!(!ready(&report));
    }

    #[test]
    fn explains_what_works_without_a_platform_layer() {
        let text = rendered(&Report {
            machine: None,
            missing_model: None,
        });
        assert!(text.contains("platform    none for"), "{text}");
        assert!(text.contains("`listen --recording` work here"), "{text}");
    }
}
