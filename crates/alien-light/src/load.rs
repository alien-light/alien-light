//! `alien-light load`, which shows how hard the PC is working, and `alien-light run --dry-run`,
//! which shows the updates that would follow it.

use std::{
    io::{self, Write},
    thread,
    time::{Duration, Instant},
};

use alien_light::{Fade, Load, UPDATE_GAP, load_colour};
use anyhow::Result;
use serde_json::json;

use crate::meter::Meter;

/// How many times to ask the fade for an update between two readings of the load.
///
/// That's a reading each second. A fade takes 2 seconds, so reading more often would barely show.
/// Each reading also costs far more than asking the fade does, and NVIDIA's driver averages a
/// GPU's load over up to a second anyway.
pub(crate) const UPDATES_PER_READING: u32 = 5;

/// Reads the loads once, and describes them as text, or as JSON.
pub(crate) fn once(as_json: bool) -> Result<String> {
    let load = Meter::start()?.read();
    Ok(if as_json {
        to_json(load)
    } else {
        to_text(load)
    })
}

/// Prints each update that would be sent, until the output closes or someone stops the program.
/// It has no way to send one.
pub(crate) fn dry_run(out: impl Write) -> Result<io::Result<()>> {
    let mut meter = Meter::start()?;
    let start = Instant::now();
    let loads = std::iter::repeat_with(|| meter.read());
    // Sleeping between calls, not until a set time, keeps each gap at least as long as the
    // fade needs. Otherwise a late call would make the next one too early, and skip it.
    Ok(follow(loads, out, || {
        thread::sleep(UPDATE_GAP);
        start.elapsed()
    }))
}

/// Writes a line for each update as the colour follows `loads`. `wait` waits for [`UPDATE_GAP`],
/// then returns the time.
fn follow(
    loads: impl Iterator<Item = Load>,
    mut out: impl Write,
    mut wait: impl FnMut() -> Duration,
) -> io::Result<()> {
    let mut fade = Fade::default();
    let mut now = Duration::ZERO;
    for load in loads {
        for _ in 0..UPDATES_PER_READING {
            if let Some(colour) = fade.update(load, now) {
                let gpu = load.gpu.map_or("no reading".to_owned(), percent);
                let (cpu, memory) = (percent(load.cpu), percent(load.memory));
                let smoothed = percent(fade.smoothed_percent());
                writeln!(
                    out,
                    "{colour}  smoothed load {smoothed} of the way to full (latest: CPU {cpu}, \
                     GPU {gpu}, memory {memory})"
                )?;
                out.flush()?;
            }
            now = wait();
        }
    }
    Ok(())
}

/// Describes the loads for an agent. The field names are an interface, so don't change them.
fn to_json(load: Load) -> String {
    let facts = json!({
        "cpu_percent": whole(load.cpu),
        "gpu_percent": load.gpu.map(whole),
        "memory_percent": whole(load.memory),
        "colour": load_colour(load).to_string(),
    });
    format!("{facts:#}\n")
}

/// Describes the loads for a person.
fn to_text(load: Load) -> String {
    format!(
        "CPU:     {}\nGPU:     {}\nMemory:  {}\nColour:  {}\n",
        percent(load.cpu),
        load.gpu.map_or("no reading".to_owned(), percent),
        percent(load.memory),
        load_colour(load),
    )
}

fn percent(load: f32) -> String {
    format!("{}%", whole(load))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is already whole, and `as` keeps it within a `u8`"
)]
fn whole(load: f32) -> u8 {
    load.round().clamp(0.0, 100.0) as u8
}

#[cfg(test)]
mod tests {
    use std::{io, iter, time::Duration};

    use alien_light::Load;
    use serde_json::{Value, json};

    use super::{follow, to_json, to_text};

    const BUSY: Load = Load {
        cpu: 12.4,
        gpu: Some(50.0),
        memory: 38.5,
    };
    const NO_GPU: Load = Load { gpu: None, ..BUSY };

    /// What `run --dry-run` prints for one load each second, without waiting for them.
    fn followed(loads: &[Load]) -> String {
        let mut out = Vec::new();
        let mut now = Duration::ZERO;
        let wait = || {
            now = now.saturating_add(Duration::from_millis(200));
            now
        };
        follow(loads.iter().copied(), &mut out, wait).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn text_shows_each_load_and_the_colour() {
        let expected = "CPU:     12%\nGPU:     50%\nMemory:  39%\nColour:  #a020ff\n";
        assert_eq!(to_text(BUSY), expected);
        let expected = "CPU:     12%\nGPU:     no reading\nMemory:  39%\nColour:  #3d52ff\n";
        assert_eq!(to_text(NO_GPU), expected);
    }

    #[test]
    fn json_holds_the_same_facts() {
        let mut expected = json!({
            "cpu_percent": 12, "gpu_percent": 50, "memory_percent": 39, "colour": "#a020ff",
        });
        let read = |load| serde_json::from_str::<Value>(&to_json(load)).unwrap();
        assert_eq!(read(BUSY), expected);
        expected["gpu_percent"] = Value::Null;
        expected["colour"] = "#3d52ff".into();
        assert_eq!(read(NO_GPU), expected);
    }

    #[test]
    fn a_dry_run_prints_a_line_for_each_update() {
        let idle = Load { cpu: 1.0, ..NO_GPU };
        let gpu = Load {
            gpu: Some(27.5),
            ..idle
        };
        // A quarter of the way takes three updates, 200 ms apart, and then the colour is steady.
        let expected = "\
#2a5cff  smoothed load 0% of the way to full (latest: CPU 1%, GPU no reading, memory 39%)
#4250ff  smoothed load 25% of the way to full (latest: CPU 1%, GPU 28%, memory 39%)
#5944ff  smoothed load 25% of the way to full (latest: CPU 1%, GPU 28%, memory 39%)
#653eff  smoothed load 25% of the way to full (latest: CPU 1%, GPU 28%, memory 39%)
";
        assert_eq!(followed(&[idle, idle, gpu, gpu, gpu]), expected);
        // A drop that hasn't lasted changes the latest readings, and not the smoothed load.
        let full = Load { cpu: 95.0, ..idle };
        let line = "smoothed load 100% of the way to full (latest: CPU 1%,";
        assert!(followed(&[idle, full, full, full, idle, idle]).contains(line));
    }

    #[test]
    fn a_dry_run_stops_when_its_output_closes() {
        struct Closed;
        impl io::Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let error = follow(iter::repeat(BUSY), Closed, || Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
