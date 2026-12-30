//! `alien-light load`, which shows how hard the PC is working, and `alien-light run --dry-run`,
//! which shows the updates that would follow it, for one colour or for the LEDs in a layout.

use std::{
    io::{self, Write},
    thread,
    time::{Duration, Instant},
};

use alien_light::{
    Climb, Colour, Direction, Ends, Fade, Load, Point, UPDATE_GAP, colour_at, load_colour,
};
use anyhow::Result;
use serde_json::json;

use crate::{
    layout::Part,
    meter::Meter,
    readings::{self, SimulatedLoad},
};

/// How many times to ask the fade for an update between two readings of the load.
///
/// That's a reading each second. A whole fade takes 2 seconds, or 5 in a sweep, so reading more
/// often would barely show. Each reading also costs far more than asking the fade does, and
/// NVIDIA's driver averages a GPU's load over up to a second anyway.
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
/// It has no way to send one. The load climbs `parts`, if there are any, or sweeps through them if
/// there's a direction to `sweep` in. It's this PC's load, unless there's a simulated one.
pub(crate) fn dry_run(
    parts: &[Part],
    sweep: Option<Direction>,
    simulated: Option<SimulatedLoad>,
    out: impl Write,
) -> Result<io::Result<()>> {
    let describe = if simulated.is_some() {
        |load: Load| format!("simulated: {}", percent(load.cpu))
    } else {
        latest
    };
    let loads = readings::start(simulated)?;
    let start = Instant::now();
    let parts = parts.iter().map(|part| (&*part.label, &*part.places));
    // Sleeping between calls, not until a set time, keeps each gap at least as long as the
    // fade needs. Otherwise a late call would make the next one too early, and skip it.
    Ok(climb(parts.collect(), sweep, loads, describe, out, || {
        thread::sleep(UPDATE_GAP);
        start.elapsed()
    }))
}

/// Writes a line for each update as the colour follows `loads`, and a line below it for each part
/// that changed. `parts` has each part's label, and where its LEDs are. `describe` says what the
/// load is, for the end of the line. `wait` waits for [`UPDATE_GAP`], then returns the time.
fn climb(
    parts: Vec<(&str, &[Point])>,
    sweep: Option<Direction>,
    loads: impl Iterator<Item = Load>,
    describe: fn(Load) -> String,
    mut out: impl Write,
    mut wait: impl FnMut() -> Duration,
) -> io::Result<()> {
    let places: Vec<_> = parts.iter().map(|(_, places)| *places).collect();
    let climb = Climb::of_parts(&places, sweep);
    // Each part and its ends, with the colours that its LEDs showed last.
    let parts = parts.into_iter().zip(climb.ends());
    let mut parts: Vec<_> = parts.map(|part| (part, Vec::new())).collect();
    let mut fade = Fade::default();
    let mut now = Duration::ZERO;
    for load in loads {
        for _ in 0..UPDATES_PER_READING {
            if let Some(position) = fade.update_climb(load, now, &climb) {
                let colour = colour_at(position);
                let load = describe(load);
                let smoothed = percent(fade.smoothed_percent());
                writeln!(
                    out,
                    "{colour}  smoothed load {smoothed} of the way to full ({load})"
                )?;
                let mut colours = climb.colours(position);
                for (((label, places), ends), shown) in &mut parts {
                    let next: Vec<Colour> = colours.by_ref().take(places.len()).collect();
                    if next != *shown {
                        writeln!(out, "  {:18}  {label}", from_first(**ends, &next))?;
                        *shown = next;
                    }
                }
                out.flush()?;
            }
            now = wait();
        }
    }
    Ok(())
}

/// Describes a reading of this PC's load, for the end of a line.
fn latest(load: Load) -> String {
    let gpu = load.gpu.map_or("no reading".to_owned(), percent);
    let (cpu, memory) = (percent(load.cpu), percent(load.memory));
    format!("latest: CPU {cpu}, GPU {gpu}, memory {memory}")
}

/// Describes a part's colours by its first and last LEDs along the path, or by one if it's level.
fn from_first(ends: Ends, colours: &[Colour]) -> String {
    let colour = |led: usize| colours.get(led).map(Colour::to_string).unwrap_or_default();
    match ends {
        Some((first, Some(last))) => format!("{} to {}", colour(first), colour(last)),
        Some((first, None)) => colour(first),
        None => String::new(),
    }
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

    use alien_light::{Direction, Load, Point};
    use serde_json::{Value, json};

    use super::{climb, latest, to_json, to_text};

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

    /// Follows the loads without a layout.
    fn follow(
        loads: impl Iterator<Item = Load>,
        out: impl io::Write,
        wait: impl FnMut() -> Duration,
    ) -> io::Result<()> {
        climb(Vec::new(), None, loads, latest, out, wait)
    }

    /// What it prints with these parts in a layout, when each wait takes `gap` milliseconds.
    fn climbed(parts: &[(&str, &[Point])], gap: u64, loads: &[Load]) -> String {
        moved(parts, None, gap, loads)
    }

    /// Does what [`climbed`] does, with a sweep if there's a direction.
    fn moved(
        parts: &[(&str, &[Point])],
        sweep: Option<Direction>,
        gap: u64,
        loads: &[Load],
    ) -> String {
        let mut out = Vec::new();
        let gap = Duration::from_millis(gap);
        let mut times = (1..).map(|call| gap.saturating_mul(call));
        let wait = || times.next().unwrap();
        let loads = loads.iter().copied();
        climb(parts.to_vec(), sweep, loads, latest, &mut out, wait).unwrap();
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
        let text = followed(&[idle, full, full, full, idle, idle]);
        assert!(text.contains(line), "{text}");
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

    /// Nothing is running, then everything is at `cpu`.
    fn rise(cpu: f32) -> Vec<Load> {
        let mut loads = vec![Load { cpu, ..NO_GPU }; 9];
        loads[0].cpu = 0.0;
        loads
    }

    #[test]
    fn a_climb_shows_each_part_that_changed_from_its_lowest_led_to_its_highest() {
        let parts: [(&str, &[Point]); 3] = [
            // Its first LED is the highest.
            ("stick", &[[0.0, 0.0, 300.0], [0.0, 0.0, 100.0]]),
            ("low", &[[0.0; 3], [9.0, 0.0, 0.0]]),
            // In the last update, only the LED between its ends changes.
            ("pole", &[[0.0; 3], [0.0, 0.0, 200.0], [0.0, 0.0, 400.0]]),
        ];
        let text = climbed(&parts, 200, &rise(50.0));
        let short = |line: &str| line.split("  smoothed").next().unwrap().to_owned();
        let text: Vec<_> = text.lines().map(short).collect();
        // The whole load is at 0, then at 0.1 to 0.5. An LED at height h is at 3 times that, less
        // 2h. So the lowest are at 0.3, 0.6, 0.9, and then 1, and one at 0.25 is 0.5 behind.
        let expected = "\
#2a5cff
  #2a5cff to #2a5cff  stick
  #2a5cff             low
  #2a5cff to #2a5cff  pole
#4250ff
  #7138ff             low
  #7138ff to #2a5cff  pole
#5944ff
  #4250ff to #2a5cff  stick
  #b320d8             low
  #b320d8 to #2a5cff  pole
#7138ff
  #882cff to #2a5cff  stick
  #ec1f61             low
  #ec1f61 to #2a5cff  pole
#882cff
  #c620b0 to #2a5cff  stick
  #ff1f3a             low
  #ff1f3a to #2a5cff  pole
#a020ff
  #ff1f3a to #2a5cff  stick
  #ff1f3a to #2a5cff  pole";
        assert_eq!(text.join("\n"), expected);
    }

    #[test]
    fn only_a_climb_prints_an_update_where_only_leds_changed() {
        // Waits of 222 ms take the whole load's colour to red one update before the highest LED.
        let loads = rise(95.0);
        let parts: [(&str, &[Point]); 2] = [("low", &[[0.0; 3]]), ("high", &[[0.0, 0.0, 9.0]])];
        let text = climbed(&parts, 222, &loads);
        let (whole, leds): (Vec<_>, Vec<_>) = text.lines().partition(|line| line.starts_with('#'));
        assert_eq!(whole[9], whole[10]);
        assert_eq!(whole.len(), 11);
        assert_eq!(leds.last(), Some(&"  #ff1f3a             high"));
        // Without a layout, the program prints what it did before there were any.
        let without = climbed(&[], 222, &loads);
        assert_eq!(without.lines().collect::<Vec<_>>(), whole[..10]);
    }

    #[test]
    fn a_sweep_shows_each_part_from_its_first_led_on_the_path_to_its_last() {
        let parts: [(&str, &[Point]); 3] = [
            ("low", &[[0.0; 3], [100.0, 0.0, 0.0]]),
            ("pole", &[[0.0, 0.0, 200.0], [0.0, 0.0, 100.0]]),
            ("high", &[[0.0, 0.0, 300.0], [100.0, 0.0, 300.0]]),
        ];
        let text = moved(&parts, Some(Direction::MinusX), 200, &rise(50.0));
        // The path is 500 mm, so the parts are at 0 to 0.2, 0.4 to 0.6, and 0.8 to 1. At half
        // load, an LED at h is at 1.5 less 2h along the line of colours, so the pole is at 0.7
        // and 0.3. At 0.4, the low part is at 1.2 and 0.8, and 0.8 is `#d91f89`.
        let last = |label| text.lines().rfind(|line| line.ends_with(label)).unwrap();
        assert_eq!(last("  low"), "  #ff1f3a to #ff1f3a  low");
        assert_eq!(last("  pole"), "  #c620b0 to #7138ff  pole");
        assert_eq!(last("  high"), "  #2a5cff to #2a5cff  high");
        assert!(text.contains("  #ff1f3a to #d91f89  low\n"), "{text}");
    }
}
