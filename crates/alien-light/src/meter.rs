//! Reads how hard the PC is working.
//!
//! This module owns every platform difference in reading load. `sysinfo` covers the CPU and memory
//! on both systems, and `nvml-wrapper` finds NVIDIA's library by the name it has on each.

use std::{
    io::{self, Write},
    thread,
};

use alien_light::Load;
use anyhow::{Context, Result, bail};
use nvml_wrapper::Nvml;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::untrusted::clean;

/// The most GPUs to read, in case the driver reports a count that can't be right.
const MOST_GPUS: u32 = 64;

/// Reads the loads, one set at a time.
pub(crate) struct Meter {
    system: System,
    gpu: Gpu,
}

impl Meter {
    /// Starts measuring, which takes about a fifth of a second.
    ///
    /// CPU load is the share of time spent working since the reading before. The very first
    /// reading has none before it, so `sysinfo` gives a false one: the average since the PC
    /// started on Linux, and 100% on Windows. This takes that reading, and waits as long as
    /// `sysinfo` asks before the next, so [`Meter::read`] never returns it.
    pub(crate) fn start() -> Result<Self> {
        let mut system = System::new().context("The CPU and memory couldn't be read.")?;
        refresh(&mut system);
        if system.cpus().is_empty() || system.total_memory() == 0 {
            bail!("The CPU and memory couldn't be read. Check that this program is allowed to.");
        }
        thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        let gpu = Gpu::new(nvidia());
        Ok(Self { system, gpu })
    }

    /// Reads each load. The CPU's covers the time since the last call, so leave at least
    /// [`MINIMUM_CPU_UPDATE_INTERVAL`] between calls.
    pub(crate) fn read(&mut self) -> Load {
        refresh(&mut self.system);
        let total = self.system.total_memory();
        // Not `used_memory`, which overflows on Linux if more is available than the total.
        let used = total.saturating_sub(self.system.available_memory());
        Load {
            cpu: self.system.global_cpu_usage(),
            gpu: self.gpu.read(|problem| {
                // The loads still print if standard error is closed.
                let _ = writeln!(io::stderr(), "{problem}");
            }),
            memory: used as f32 / total as f32 * 100.0,
        }
    }
}

/// Reads the CPU and memory, and nothing else that `sysinfo` offers.
fn refresh(system: &mut System) {
    system.refresh_cpu_usage();
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
}

/// A source of GPU load that's dropped for good the first time it fails.
struct Gpu {
    source: Option<Box<dyn FnMut() -> Result<f32>>>,
}

impl Gpu {
    fn new(source: impl FnMut() -> Result<f32> + 'static) -> Self {
        Self {
            source: Some(Box::new(source)),
        }
    }

    /// Reads the load. If that fails, calls `tell` with what happened, and never tries again.
    fn read(&mut self, tell: impl FnOnce(&str)) -> Option<f32> {
        match self.source.as_mut()?() {
            Ok(load) => Some(load),
            Err(error) => {
                self.source = None;
                tell(&format!(
                    "The GPU's load couldn't be read, so the CPU and memory set the colour. Alien \
                     Light reads only NVIDIA GPUs. If you have one, check its driver, then start \
                     this again. The reason given: {}",
                    clean(&error.to_string())
                ));
                None
            }
        }
    }
}

/// Reads NVIDIA's GPUs. The first call loads the driver's library, which is slow, and keeps it.
fn nvidia() -> impl FnMut() -> Result<f32> {
    let mut loaded = None;
    move || {
        let nvml = match &loaded {
            Some(nvml) => nvml,
            None => loaded.insert(Nvml::init()?),
        };
        let count = nvml.device_count()?.min(MOST_GPUS);
        highest((0..count).map(|index| {
            let rates = nvml.device_by_index(index)?.utilization_rates()?;
            Ok(rates.gpu)
        }))
    }
}

/// The highest of the GPUs' loads, as a percentage. A GPU that can't be read is left out, unless
/// none can.
fn highest(loads: impl Iterator<Item = Result<u32>>) -> Result<f32> {
    let mut highest = None;
    let mut failure = None;
    for load in loads {
        match load {
            Ok(load) => highest = highest.max(Some(load)),
            Err(error) => failure = Some(error),
        }
    }
    match (highest, failure) {
        (Some(load), _) => Ok(load.min(100) as f32),
        (None, Some(error)) => Err(error),
        (None, None) => bail!("NVIDIA's driver found no GPUs"),
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::{Gpu, highest};

    #[test]
    fn a_gpu_that_fails_is_reported_once_and_left_alone() {
        let mut calls = 0;
        let mut gpu = Gpu::new(move || {
            calls += 1;
            match calls {
                1 => Ok(40.0),
                2 => Err(anyhow!("fell off\u{1b} the bus")),
                _ => panic!("read again after it failed"),
            }
        });
        let mut told = Vec::new();
        let loads = [(); 4].map(|()| gpu.read(|problem| told.push(problem.to_owned())));
        assert_eq!(loads, [Some(40.0), None, None, None]);
        let [problem] = &told[..] else {
            panic!("{told:?}")
        };
        assert!(problem.starts_with("The GPU's load couldn't be read"));
        assert!(problem.ends_with("fell off\u{fffd} the bus"), "{problem}");
    }

    #[test]
    fn the_busiest_gpu_that_can_be_read_counts() {
        let failed = || Err(anyhow!("not supported"));
        let read = |loads: Vec<_>| highest(loads.into_iter()).map_err(|error| error.to_string());
        assert_eq!(read(vec![Ok(3), Ok(70), Ok(20)]), Ok(70.0));
        assert_eq!(read(vec![Ok(0), failed()]), Ok(0.0));
        assert_eq!(read(vec![Ok(u32::MAX)]), Ok(100.0));
        assert_eq!(read(vec![failed()]), Err("not supported".to_owned()));
        let none = "NVIDIA's driver found no GPUs";
        assert_eq!(read(Vec::new()), Err(none.to_owned()));
    }
}
