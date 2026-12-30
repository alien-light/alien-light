//! The loads that `alien-light run` follows, which are this PC's, or simulated with
//! `--simulate-load`.

use std::{
    io::{self, Write},
    iter,
};

use alien_light::Load;
use anyhow::Result;

use crate::meter::Meter;

/// The patterns that `--simulate-load` takes as well as a number, for Tab to offer.
pub(crate) const PATTERNS: [&str; 3] = ["rise", "jump", "blips"];

/// A simulated load, as a percentage for each reading. It repeats after the last one.
///
/// It counts readings and not the time, so it's the same on every run. A reading lasts about a
/// second.
#[derive(Clone, Debug)]
pub(crate) struct SimulatedLoad(Vec<f32>);

impl SimulatedLoad {
    /// Reads what `--simulate-load` was given.
    pub(crate) fn parse(given: &str) -> Result<Self, &'static str> {
        let hold = iter::repeat_n::<f32>;
        let risen = |readings: u8| f32::from(readings) / 30.0 * 100.0;
        let cycle = match given {
            "rise" => (0..30)
                .map(risen)
                .chain(hold(100.0, 10))
                .chain((1..=30).rev().map(risen))
                .chain(hold(0.0, 10))
                .collect(),
            "jump" => [0_u8, 0, 0, 10, 20, 30, 30, 30, 30, 20, 10, 0]
                .map(risen)
                .into(),
            "blips" => [(0.0, 10), (16.0, 4), (0.0, 10), (10.0, 4)]
                .into_iter()
                .flat_map(|(load, readings)| hold(load, readings))
                .collect(),
            _ => match given.parse::<u8>() {
                Ok(percent @ 0..=100) => vec![percent.into()],
                _ => return Err("use a whole number from 0 to 100, `rise`, `jump`, or `blips`"),
            },
        };
        Ok(Self(cycle))
    }

    /// Each reading, without end. It counts as the CPU's load.
    fn loads(self) -> impl Iterator<Item = Load> {
        self.0.into_iter().cycle().map(|cpu| Load {
            cpu,
            gpu: None,
            memory: 0.0,
        })
    }
}

/// Starts the readings to follow: the simulated ones if there are any, and otherwise this PC's.
///
/// It says when they're simulated, so call it once nothing else can be wrong with the command.
pub(crate) fn start(simulated: Option<SimulatedLoad>) -> Result<Box<dyn Iterator<Item = Load>>> {
    let Some(simulated) = simulated else {
        let mut meter = Meter::start()?;
        return Ok(Box::new(iter::repeat_with(move || meter.read())));
    };
    // The load is still followed if standard error is closed.
    let _ = writeln!(
        io::stderr(),
        "Alien Light is following a simulated load, not this PC's. To follow this PC's, leave out \
         `--simulate-load`."
    );
    Ok(Box::new(simulated.loads()))
}

#[cfg(test)]
mod tests {
    use super::{Load, SimulatedLoad};

    /// The CPU's load in each of the first readings, after a check that nothing else has a load.
    fn cpu(given: &str, readings: usize) -> Vec<f32> {
        let loads = SimulatedLoad::parse(given).unwrap().loads().take(readings);
        let cpu = |load: Load| {
            assert_eq!((load.gpu, load.memory), (None, 0.0), "{given}");
            load.cpu
        };
        loads.map(cpu).collect()
    }

    /// Each load in the first readings, with how many readings in a row have it.
    fn runs(given: &str, readings: usize) -> Vec<(f32, usize)> {
        let cpu = cpu(given, readings);
        let runs = cpu.chunk_by(|a, b| a == b);
        runs.map(|run| (run[0], run.len())).collect()
    }

    #[test]
    fn a_number_holds_that_load() {
        for (given, load) in [("0", 0.0), ("50", 50.0), ("100", 100.0)] {
            assert_eq!(runs(given, 200), [(load, 200)]);
        }
    }

    #[test]
    fn rise_climbs_and_falls_evenly_with_a_hold_at_each_end_then_repeats() {
        for (reading, load) in cpu("rise", 240).into_iter().enumerate() {
            let at = (reading % 80) as f32;
            // The climb starts at 0, and the fall ends at 70. Each is at full 30 readings away.
            let expected = at.min(70.0 - at).clamp(0.0, 30.0) * 100.0 / 30.0;
            assert!((load - expected).abs() < 0.001, "{reading}: {load}");
        }
    }

    #[test]
    fn jump_rises_and_falls_in_three_readings_each_then_repeats() {
        let thirds = [0, 0, 0, 1, 2, 3, 3, 3, 3, 2, 1, 0].repeat(3);
        for (reading, (load, third)) in cpu("jump", 36).into_iter().zip(thirds).enumerate() {
            let expected = third as f32 * 100.0 / 3.0;
            assert!((load - expected).abs() < 0.001, "{reading}: {load}");
        }
    }

    #[test]
    fn blips_are_two_small_bumps_then_repeat() {
        let cycle = [(0.0, 10), (16.0, 4), (0.0, 10), (10.0, 4)];
        assert_eq!(runs("blips", 56), cycle.repeat(2));
    }
}
