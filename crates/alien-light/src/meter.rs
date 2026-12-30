//! Reads how hard the PC is working.
//!
//! This module owns every platform difference in reading load. `sysinfo` covers the CPU and memory
//! on both systems. `nvml-wrapper` loads NVIDIA's library by its name on Linux, and by its full
//! path on Windows.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
    thread,
    time::Duration,
};

use alien_light::Load;
use anyhow::{Context, Error, Result, bail};
use nvml_wrapper::Nvml;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::untrusted::clean;

/// The most GPUs to read, in case the driver reports a count that can't be right.
const MOST_GPUS: u32 = 64;

/// Reads the CPU and memory. The tests stand in for it.
pub(crate) trait Pc {
    /// Takes a new reading.
    fn refresh(&mut self);
    /// Waits between two readings.
    fn wait(&mut self, time: Duration);
    /// The CPU and memory loads in the last reading, or `None` if they couldn't be read.
    fn loads(&self) -> Option<(f32, f32)>;
}

impl Pc for System {
    /// Reads the CPU and memory, and nothing else that `sysinfo` offers.
    fn refresh(&mut self) {
        self.refresh_cpu_usage();
        self.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    }

    fn wait(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn loads(&self) -> Option<(f32, f32)> {
        let total = self.total_memory();
        if self.cpus().is_empty() || total == 0 {
            return None;
        }
        // Not `used_memory`, which overflows on Linux if more is available than the total.
        let used = total.saturating_sub(self.available_memory());
        Some((self.global_cpu_usage(), used as f32 / total as f32 * 100.0))
    }
}

/// Reads the loads, one set at a time.
pub(crate) struct Meter<P> {
    pc: P,
    /// Whether a failure to read the PC has been reported.
    told: bool,
    gpus: Gpus,
}

impl Meter<System> {
    /// Starts measuring this PC, which takes about a fifth of a second.
    pub(crate) fn start() -> Result<Self> {
        // Loading NVIDIA's library is slow, so do it before the CPU's first reading.
        let gpus = Gpus::new(nvidia(), warn);
        let pc = System::new().context("The CPU and memory couldn't be read.")?;
        Self::new(pc, gpus)
    }
}

impl<P: Pc> Meter<P> {
    /// CPU load is the share of time spent working since the reading before. The very first
    /// reading has none before it, so `sysinfo` gives a false one: the average since the PC
    /// started on Linux, and 100% on Windows. This takes that reading, and waits as long as
    /// `sysinfo` asks before the next, so [`Meter::read`] never returns it.
    fn new(mut pc: P, gpus: Gpus) -> Result<Self> {
        pc.refresh();
        if pc.loads().is_none() {
            bail!("The CPU and memory couldn't be read. Check that this program is allowed to.");
        }
        pc.wait(MINIMUM_CPU_UPDATE_INTERVAL);
        Ok(Self {
            pc,
            told: false,
            gpus,
        })
    }

    /// Reads each load. The CPU's covers the time since the last call, so leave at least
    /// [`MINIMUM_CPU_UPDATE_INTERVAL`] between calls.
    pub(crate) fn read(&mut self) -> Load {
        self.read_and_tell(warn)
    }

    /// Reads each load, and calls `tell` with each problem the first time it happens.
    fn read_and_tell(&mut self, mut tell: impl FnMut(&str)) -> Load {
        self.pc.refresh();
        let loads = self.pc.loads();
        if loads.is_none() && !std::mem::replace(&mut self.told, true) {
            tell(
                "The CPU and memory couldn't be read, so they count as 0%. Check that this \
                 program is allowed to read them, then start this again.",
            );
        }
        let (cpu, memory) = loads.unwrap_or_default();
        let gpu = self.gpus.read(&mut tell);
        Load { cpu, gpu, memory }
    }
}

/// Says what went wrong. The loads still print if standard error is closed.
fn warn(problem: &str) {
    let _ = writeln!(io::stderr(), "{problem}");
}

/// Reads one GPU's load, as a percentage.
type Gpu = Box<dyn FnMut() -> Result<u32>>;

/// The GPUs that can still be read. One that fails is reported once, and dropped for good.
struct Gpus(Vec<Gpu>);

impl Gpus {
    fn new(found: Result<Vec<Gpu>>, tell: impl FnOnce(&str)) -> Self {
        Self(found.unwrap_or_else(|error| {
            tell(&none_left(&error));
            Vec::new()
        }))
    }

    /// The highest load, or `None` when no GPU is left. Calls `tell` with each problem.
    fn read(&mut self, mut tell: impl FnMut(&str)) -> Option<f32> {
        let mut highest = None;
        let mut failures = Vec::new();
        self.0.retain_mut(|gpu| match gpu() {
            Ok(load) => {
                highest = highest.max(Some(load));
                true
            }
            Err(error) => {
                failures.push(error);
                false
            }
        });
        if self.0.is_empty() {
            // One message covers every GPU that failed just now.
            if let Some(error) = failures.last() {
                tell(&none_left(error));
            }
        } else {
            for error in &failures {
                tell(&format!(
                    "One GPU's load couldn't be read, so its load no longer counts. The other \
                     GPUs still do. Check its driver, then start this again. The reason given: {}",
                    clean(&error.to_string())
                ));
            }
        }
        highest.map(|load| load.min(100) as f32)
    }
}

fn none_left(error: &Error) -> String {
    format!(
        "The GPU's load couldn't be read, so the CPU and memory set the colour. Alien Light reads \
         only NVIDIA GPUs. If you have one, check its driver, then start this again. The reason \
         given: {}",
        clean(&error.to_string())
    )
}

/// Finds NVIDIA's GPUs, through the library that comes with the driver.
fn nvidia() -> Result<Vec<Gpu>> {
    let nvml = Rc::new(if cfg!(windows) {
        let path = windows_library(std::env::var_os("SystemRoot"))?;
        Nvml::builder().lib_path(path.as_os_str()).init()?
    } else {
        Nvml::init()?
    });
    let count = nvml.device_count()?.min(MOST_GPUS);
    if count == 0 {
        bail!("NVIDIA's driver found no GPUs");
    }
    let gpu = |index| -> Gpu {
        let nvml = Rc::clone(&nvml);
        Box::new(move || Ok(nvml.device_by_index(index)?.utilization_rates()?.gpu))
    };
    Ok((0..count).map(gpu).collect())
}

/// The full path of NVIDIA's library on Windows, where `system_root` is Windows' own folder.
///
/// Given only a name, Windows also looks in the program's folder, the current folder, and `PATH`,
/// where anyone could have put one. So this never falls back to the name.
fn windows_library(system_root: Option<OsString>) -> Result<PathBuf> {
    let root = PathBuf::from(system_root.unwrap_or_default());
    if !root.is_absolute() {
        bail!("SystemRoot doesn't give the full path of Windows' folder");
    }
    Ok(root.join("System32").join("nvml.dll"))
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use anyhow::{Result, anyhow};

    use super::{Gpu, Gpus, Meter, Pc, windows_library};

    /// Acts as `sysinfo` does: the first reading is false, and so is one that comes too soon.
    #[derive(Default)]
    struct FakePc {
        waited: Option<Duration>,
        cpu: f32,
        broken: bool,
    }

    impl Pc for FakePc {
        fn refresh(&mut self) {
            let enough = self.waited >= Some(Duration::from_millis(200));
            self.cpu = if enough { 7.0 } else { 100.0 };
            self.waited = Some(Duration::ZERO);
        }
        fn wait(&mut self, time: Duration) {
            self.waited = self.waited.map(|waited| waited.saturating_add(time));
        }
        fn loads(&self) -> Option<(f32, f32)> {
            (!self.broken).then_some((self.cpu, 40.0))
        }
    }

    /// A GPU that gives each of `loads` in turn, fails, and must not be read again.
    fn gpu(loads: &'static [u32]) -> Gpu {
        let mut turns = loads
            .iter()
            .map(|load| Ok(*load))
            .chain([Err("lost\u{1b}")]);
        Box::new(move || {
            let turn = turns.next().expect("a failed GPU shouldn't be read again");
            turn.map_err(|reason| anyhow!(reason))
        })
    }

    /// Reads the GPUs three times. Returns the loads, and the start of each problem reported.
    fn read(found: Result<Vec<Gpu>>) -> ([Option<f32>; 3], Vec<String>) {
        let mut told = Vec::new();
        let mut tell = |problem: &str| {
            let (start, reason) = problem.split_once(" load couldn't be read").unwrap();
            assert!(reason.ends_with("lost\u{fffd}"), "{reason:?}");
            told.push(start.to_owned());
        };
        let mut gpus = Gpus::new(found, &mut tell);
        let loads = [(); 3].map(|()| gpus.read(&mut tell));
        (loads, told)
    }

    #[test]
    fn the_false_first_cpu_reading_is_never_returned() {
        let mut meter = Meter::new(FakePc::default(), Gpus(Vec::new())).unwrap();
        assert_eq!(meter.read().cpu, 7.0);
    }

    #[test]
    fn a_pc_that_stops_reading_is_reported_once_and_counts_as_0() {
        let mut meter = Meter::new(FakePc::default(), Gpus(Vec::new())).unwrap();
        let mut told = Vec::new();
        // It breaks, works again, and breaks again.
        let loads = [false, true, true, false, true].map(|broken| {
            meter.pc.broken = broken;
            let load = meter.read_and_tell(|problem| told.push(problem.to_owned()));
            load.memory
        });
        assert_eq!(loads, [40.0, 0.0, 0.0, 40.0, 0.0]);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].starts_with("The CPU and memory couldn't be read"),
            "{told:?}"
        );
    }

    #[test]
    fn windows_loads_nvidias_library_only_from_its_own_folder() {
        let root = Path::new(if cfg!(windows) {
            r"C:\Windows"
        } else {
            "/Windows"
        });
        let path = windows_library(Some(root.into())).unwrap();
        assert_eq!(path, root.join("System32").join("nvml.dll"));
        assert!(path.is_absolute(), "{path:?}");
        // Without the whole path, it's an error and never the bare name.
        for wrong in [None, Some(""), Some("Windows"), Some("C:Windows")] {
            let error = windows_library(wrong.map(Into::into)).unwrap_err();
            assert!(error.to_string().contains("SystemRoot"), "{wrong:?}");
        }
    }

    #[test]
    fn the_busiest_gpu_sets_the_load() {
        let (loads, told) = read(Ok(vec![gpu(&[3, 9, 0]), gpu(&[70, 8, u32::MAX])]));
        assert_eq!(loads, [Some(70.0), Some(9.0), Some(100.0)]);
        assert!(told.is_empty(), "{told:?}");
    }

    #[test]
    fn each_gpu_that_fails_is_reported_once_and_left_out() {
        let (one, last) = ("One GPU's", "The GPU's");
        // The busy one fails while the idle one still answers, whichever comes first.
        let left = [Some(90.0), Some(1.0), Some(1.0)];
        assert_eq!(
            read(Ok(vec![gpu(&[90]), gpu(&[1; 3])])),
            (left, vec![one.into()])
        );
        assert_eq!(
            read(Ok(vec![gpu(&[1; 3]), gpu(&[90])])),
            (left, vec![one.into()])
        );
        // One after the other, then both at once.
        let (loads, told) = read(Ok(vec![gpu(&[]), gpu(&[5])]));
        assert_eq!(
            (loads, told),
            ([Some(5.0), None, None], vec![one.into(), last.into()])
        );
        let (loads, told) = read(Ok(vec![gpu(&[5]), gpu(&[5])]));
        assert_eq!((loads, told), ([Some(5.0), None, None], vec![last.into()]));
        // No driver from the start.
        assert_eq!(
            read(Err(anyhow!("lost\u{1b}"))),
            ([None; 3], vec![last.into()])
        );
    }
}
