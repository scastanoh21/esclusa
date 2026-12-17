//! Host CPU, load average and Linux pressure metrics.
//!
//! CPU busy is reported in basis points from cumulative counter deltas: Linux
//! reads the aggregate `cpu` line of `/proc/stat`, while macOS reads
//! `host_statistics(HOST_CPU_LOAD_INFO)`. Load averages are reported in
//! hundredths from `/proc/loadavg` or `getloadavg`. Linux PSI reports `some`
//! `avg10` in hundredths of a percent (basis points) from procfs; macOS has no
//! PSI and reports `unknown`. Missing, malformed, non-advancing or regressing
//! inputs never produce a fabricated zero: a regressing counter resets the CPU
//! baseline and yields `unknown` for that reading.

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuTimes {
    busy: u128,
    idle: u128,
}

#[derive(Default)]
pub struct Meter {
    cpu: Option<CpuTimes>,
    last_ms: Option<u64>,
    #[cfg(target_os = "linux")]
    root: Option<PathBuf>,
}

impl Meter {
    fn begin(&mut self, now_ms: u64) {
        if self
            .last_ms
            .is_some_and(|last| now_ms < last || now_ms.saturating_sub(last) > 1500)
        {
            self.cpu = None;
        }
        self.last_ms = Some(now_ms);
    }
}

#[cfg(target_os = "linux")]
impl Meter {
    /// Read host metrics. The default meter reads the live host procfs; the
    /// optional root exists only for synthetic filesystem tests.
    pub fn read(&mut self, now_ms: u64) -> Vec<String> {
        self.begin(now_ms);
        let root = self.root.as_deref().unwrap_or(Path::new("/"));
        linux::measure(root, &mut self.cpu)
    }
}

#[cfg(target_os = "macos")]
impl Meter {
    pub fn read(&mut self, now_ms: u64) -> Vec<String> {
        self.begin(now_ms);
        let cpu = match macos::query_cpu_ticks() {
            Some(current) => advance_cpu_baseline(&mut self.cpu, current),
            None => {
                self.cpu = None;
                None
            }
        };
        macos::assemble(cpu, macos::query_loads())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Meter {
    pub fn read(&mut self, now_ms: u64) -> Vec<String> {
        self.begin(now_ms);
        emit(None, [None; 3], [None; 3])
    }
}

/// Advance the CPU counter baseline and return delta busy basis points. The
/// first reading, a regressing counter, or a zero delta yields `None`, which is
/// formatted as `unknown` rather than zero.
fn advance_cpu_baseline(baseline: &mut Option<CpuTimes>, current: CpuTimes) -> Option<u64> {
    let Some(previous) = *baseline else {
        *baseline = Some(current);
        return None;
    };
    if current.busy < previous.busy || current.idle < previous.idle {
        *baseline = Some(current);
        return None;
    }
    *baseline = Some(current);
    let busy_delta = current.busy - previous.busy;
    let idle_delta = current.idle - previous.idle;
    let total_delta = busy_delta + idle_delta;
    if total_delta == 0 || busy_delta > total_delta {
        return None;
    }
    let busy_bp = (busy_delta * 10_000 + total_delta / 2) / total_delta;
    u64::try_from(busy_bp).ok()
}

fn emit(cpu_bp: Option<u64>, loads: [Option<u64>; 3], psi: [Option<u64>; 3]) -> Vec<String> {
    let mut out = Vec::with_capacity(7);
    push_metric(&mut out, "cpu_bp", cpu_bp);
    push_metric(&mut out, "load1", loads[0]);
    push_metric(&mut out, "load5", loads[1]);
    push_metric(&mut out, "load15", loads[2]);
    push_metric(&mut out, "psi_cpu_bp", psi[0]);
    push_metric(&mut out, "psi_memory_bp", psi[1]);
    push_metric(&mut out, "psi_io_bp", psi[2]);
    out
}

fn push_metric(out: &mut Vec<String>, key: &str, value: Option<u64>) {
    match value {
        Some(value) => out.push(format!("{key}={value}")),
        None => out.push(format!("{key}=unknown")),
    }
}

#[cfg(any(test, target_os = "linux"))]
mod linux {
    use std::fs;
    use std::path::Path;

    use super::{CpuTimes, advance_cpu_baseline, emit};

    fn parse_fixed_hundredths(raw: &str) -> Option<u64> {
        let (whole, fraction) = match raw.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (raw, None),
        };
        if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let whole_value = whole.parse::<u64>().ok()?;
        let fraction_value = match fraction {
            None => 0,
            Some(fraction) => {
                if fraction.is_empty()
                    || fraction.len() > 2
                    || !fraction.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return None;
                }
                let value = fraction.parse::<u64>().ok()?;
                if fraction.len() == 1 {
                    value * 10
                } else {
                    value
                }
            }
        };
        whole_value.checked_mul(100)?.checked_add(fraction_value)
    }

    fn parse_proc_stat(text: &str) -> Option<CpuTimes> {
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let Some(label) = fields.next() else {
                continue;
            };
            if label != "cpu" {
                continue;
            }
            let mut values = Vec::new();
            for field in fields {
                values.push(field.parse::<u64>().ok()?);
            }
            if values.len() < 4 {
                return None;
            }
            let value = |index: usize| u128::from(values.get(index).copied().unwrap_or(0));
            let busy = value(0) + value(1) + value(2) + value(5) + value(6) + value(7);
            let idle = value(3) + value(4);
            return Some(CpuTimes { busy, idle });
        }
        None
    }

    fn parse_loadavg(text: &str) -> [Option<u64>; 3] {
        let mut fields = text.split_whitespace();
        [
            fields.next().and_then(parse_fixed_hundredths),
            fields.next().and_then(parse_fixed_hundredths),
            fields.next().and_then(parse_fixed_hundredths),
        ]
    }

    fn parse_psi_some_avg10(text: &str) -> Option<u64> {
        let mut found: Option<u64> = None;
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let Some(kind) = fields.next() else {
                continue;
            };
            if kind != "some" {
                continue;
            }
            if found.is_some() {
                return None;
            }
            let mut value = None;
            for field in fields {
                if let Some(raw) = field.strip_prefix("avg10=") {
                    let parsed = parse_fixed_hundredths(raw)?;
                    if parsed > 10_000 || value.replace(parsed).is_some() {
                        return None;
                    }
                }
            }
            found = Some(value?);
        }
        found
    }

    fn read_psi(root: &Path, name: &str) -> Option<u64> {
        let text = fs::read_to_string(root.join("proc/pressure").join(name)).ok()?;
        parse_psi_some_avg10(&text)
    }

    pub(super) fn measure(root: &Path, cpu_baseline: &mut Option<CpuTimes>) -> Vec<String> {
        let cpu = match fs::read_to_string(root.join("proc/stat"))
            .ok()
            .and_then(|s| parse_proc_stat(&s))
        {
            Some(current) => advance_cpu_baseline(cpu_baseline, current),
            None => {
                *cpu_baseline = None;
                None
            }
        };
        let loads = match fs::read_to_string(root.join("proc/loadavg")) {
            Ok(text) => parse_loadavg(&text),
            Err(_) => [None; 3],
        };
        let pressures = [
            read_psi(root, "cpu"),
            read_psi(root, "memory"),
            read_psi(root, "io"),
        ];
        emit(cpu, loads, pressures)
    }

    #[cfg(test)]
    mod tests {
        #[cfg(target_os = "linux")]
        use super::super::Meter;
        use super::*;

        fn write(root: &Path, relative: &str, content: &str) {
            let path = root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, content).unwrap();
        }

        fn cpu_stat(values: &[u64]) -> String {
            let line = values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            format!("cpu  {line}\ncpu0 1 2 3 4\n")
        }

        fn write_pressure_fixture(root: &Path) {
            write(
                root,
                "proc/pressure/cpu",
                "some avg10=1.25 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            );
            write(
                root,
                "proc/pressure/memory",
                "some avg10=0.50 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            );
            write(
                root,
                "proc/pressure/io",
                "some avg10=12.34 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            );
        }

        #[test]
        fn parses_fixed_hundredths_loadavg_and_proc_stat_synthetically() {
            assert_eq!(parse_fixed_hundredths("0"), Some(0));
            assert_eq!(parse_fixed_hundredths("0.5"), Some(50));
            assert_eq!(parse_fixed_hundredths("0.52"), Some(52));
            assert_eq!(parse_fixed_hundredths("12.34"), Some(1234));
            assert_eq!(parse_fixed_hundredths("1."), None);
            assert_eq!(parse_fixed_hundredths(".5"), None);
            assert_eq!(parse_fixed_hundredths("-1"), None);
            assert_eq!(parse_fixed_hundredths("1.234"), None);
            assert_eq!(parse_fixed_hundredths("abc"), None);
            assert_eq!(parse_fixed_hundredths(""), None);

            assert_eq!(
                parse_loadavg("0.52 1.00 10.05 2/3 4\n"),
                [Some(52), Some(100), Some(1005)]
            );
            assert_eq!(parse_loadavg("0.5 7 12.345"), [Some(50), Some(700), None]);
            assert_eq!(parse_loadavg(""), [None, None, None]);

            let parsed =
                parse_proc_stat("cpu  10 2 3 40 5 6 7 8 9 10\ncpu0 999 999 999 999\nintr 1 2\n")
                    .unwrap();
            assert_eq!(parsed, CpuTimes { busy: 36, idle: 45 });
            assert_eq!(
                parse_proc_stat("cpu 10 0 0 10\n").unwrap(),
                CpuTimes { busy: 10, idle: 10 }
            );
            assert!(parse_proc_stat("cpu0 1 2 3 4\n").is_none());
            assert!(parse_proc_stat("cpu 1 2 3\n").is_none());
            assert!(parse_proc_stat("cpu 1 2 x 4\n").is_none());
            assert!(parse_proc_stat("").is_none());
        }

        #[test]
        fn parses_psi_some_avg10_and_rejects_invalid_values() {
            let text = "some avg10=12.34 avg60=0.00 avg300=0.00 total=0\nfull avg10=99.00 avg60=0.00 avg300=0.00 total=0\n";
            assert_eq!(parse_psi_some_avg10(text), Some(1234));
            assert_eq!(parse_psi_some_avg10("some avg10=100.00\n"), Some(10_000));
            assert_eq!(parse_psi_some_avg10("some avg10=100.01\n"), None);
            assert_eq!(parse_psi_some_avg10("full avg10=1.00\n"), None);
            assert_eq!(parse_psi_some_avg10("some avg60=1.00\n"), None);
            assert_eq!(parse_psi_some_avg10("some avg10=oops\n"), None);
            assert_eq!(parse_psi_some_avg10("some avg10=1.00 avg10=2.00\n"), None);
            assert_eq!(
                parse_psi_some_avg10("some avg10=1.00\nsome avg10=2.00\n"),
                None
            );
            assert_eq!(parse_psi_some_avg10(""), None);
        }

        #[test]
        fn synthetic_procfs_reports_deltas_loads_and_psi() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write(root, "proc/stat", &cpu_stat(&[100, 0, 0, 100, 0, 0, 0, 0]));
            write(root, "proc/loadavg", "0.52 1.50 0.05 2/123 456\n");
            write_pressure_fixture(root);

            let mut baseline = None;
            let first = measure(root, &mut baseline);
            assert_eq!(
                first,
                vec![
                    "cpu_bp=unknown".to_owned(),
                    "load1=52".to_owned(),
                    "load5=150".to_owned(),
                    "load15=5".to_owned(),
                    "psi_cpu_bp=125".to_owned(),
                    "psi_memory_bp=50".to_owned(),
                    "psi_io_bp=1234".to_owned(),
                ]
            );

            write(root, "proc/stat", &cpu_stat(&[150, 0, 0, 150, 0, 0, 0, 0]));
            write(root, "proc/loadavg", "0.00 0.25 10.00 1/9 10\n");
            write(
                root,
                "proc/pressure/memory",
                "some avg10=7.50 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            );
            let second = measure(root, &mut baseline);
            assert_eq!(
                second,
                vec![
                    "cpu_bp=5000".to_owned(),
                    "load1=0".to_owned(),
                    "load5=25".to_owned(),
                    "load15=1000".to_owned(),
                    "psi_cpu_bp=125".to_owned(),
                    "psi_memory_bp=750".to_owned(),
                    "psi_io_bp=1234".to_owned(),
                ]
            );
        }

        #[test]
        fn synthetic_counter_regression_resets_baseline() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut baseline = None;
            write(root, "proc/stat", &cpu_stat(&[100, 0, 0, 100]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[150, 0, 0, 150]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=5000");

            write(root, "proc/stat", &cpu_stat(&[40, 0, 0, 40]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[60, 0, 0, 40]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=10000");

            write(root, "proc/stat", &cpu_stat(&[70, 0, 0, 10]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[70, 0, 0, 10]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[70, 0, 0, 20]));
            assert_eq!(measure(root, &mut baseline)[0], "cpu_bp=0");
        }

        #[test]
        fn synthetic_missing_or_malformed_inputs_are_unknown_not_zero() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut baseline = None;
            assert_eq!(
                measure(root, &mut baseline),
                vec![
                    "cpu_bp=unknown".to_owned(),
                    "load1=unknown".to_owned(),
                    "load5=unknown".to_owned(),
                    "load15=unknown".to_owned(),
                    "psi_cpu_bp=unknown".to_owned(),
                    "psi_memory_bp=unknown".to_owned(),
                    "psi_io_bp=unknown".to_owned(),
                ]
            );

            write(root, "proc/stat", &cpu_stat(&[100, 0, 0, 100]));
            write(root, "proc/loadavg", "0.52 broken 0.05\n");
            write(
                root,
                "proc/pressure/cpu",
                "some avg10=1.25 avg60=0.00 avg300=0.00 total=0\n",
            );
            write(root, "proc/pressure/memory", "some avg60=1.00\n");
            let partial = measure(root, &mut baseline);
            assert_eq!(
                partial,
                vec![
                    "cpu_bp=unknown".to_owned(),
                    "load1=52".to_owned(),
                    "load5=unknown".to_owned(),
                    "load15=5".to_owned(),
                    "psi_cpu_bp=125".to_owned(),
                    "psi_memory_bp=unknown".to_owned(),
                    "psi_io_bp=unknown".to_owned(),
                ]
            );
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn meter_resets_cpu_baseline_when_clock_regresses() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut meter = Meter {
                root: Some(root.to_path_buf()),
                ..Default::default()
            };
            write(root, "proc/stat", &cpu_stat(&[100, 0, 0, 100]));
            assert_eq!(meter.read(1000)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[150, 0, 0, 150]));
            assert_eq!(meter.read(2000)[0], "cpu_bp=5000");
            write(root, "proc/stat", &cpu_stat(&[200, 0, 0, 200]));
            assert_eq!(meter.read(1500)[0], "cpu_bp=unknown");
            write(root, "proc/stat", &cpu_stat(&[250, 0, 0, 250]));
            assert_eq!(meter.read(1600)[0], "cpu_bp=5000");
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
mod macos {
    use super::CpuTimes;

    #[cfg(target_os = "macos")]
    use std::ffi::c_int;

    #[cfg(target_os = "macos")]
    const KERN_SUCCESS: c_int = 0;
    #[cfg(target_os = "macos")]
    const HOST_CPU_LOAD_INFO: c_int = 3;
    #[cfg(target_os = "macos")]
    const CPU_LOAD_INFO_WORDS: u32 = 4;

    #[cfg(target_os = "macos")]
    #[link(name = "System")]
    unsafe extern "C" {
        fn mach_host_self() -> u32;
        static mach_task_self_: u32;
        fn mach_port_deallocate(task: u32, name: u32) -> c_int;
        fn host_statistics(
            host: u32,
            flavor: c_int,
            host_info_out: *mut c_int,
            host_info_out_count: *mut u32,
        ) -> c_int;
        fn getloadavg(loadavg: *mut f64, nelem: c_int) -> c_int;
    }

    /// CPU tick order from `mach/host_info.h`: user, system, idle, nice.
    fn cpu_times_from_ticks(ticks: [u32; 4]) -> CpuTimes {
        let user = u128::from(ticks[0]);
        let system = u128::from(ticks[1]);
        let idle = u128::from(ticks[2]);
        let nice = u128::from(ticks[3]);
        CpuTimes {
            busy: user + system + nice,
            idle,
        }
    }

    fn load_to_hundredths(value: f64) -> Option<u64> {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        let scaled = value * 100.0;
        if !scaled.is_finite() || scaled > u64::MAX as f64 {
            return None;
        }
        Some(scaled.round() as u64)
    }

    fn convert_loads(loads: [f64; 3]) -> [Option<u64>; 3] {
        [
            load_to_hundredths(loads[0]),
            load_to_hundredths(loads[1]),
            load_to_hundredths(loads[2]),
        ]
    }

    pub(super) fn assemble(cpu_bp: Option<u64>, loads: [Option<u64>; 3]) -> Vec<String> {
        super::emit(cpu_bp, loads, [None; 3])
    }

    #[cfg(target_os = "macos")]
    pub(super) fn query_cpu_ticks() -> Option<CpuTimes> {
        let host = unsafe { mach_host_self() };
        if host == 0 {
            return None;
        }
        let mut raw = [0u32; CPU_LOAD_INFO_WORDS as usize];
        let mut count = CPU_LOAD_INFO_WORDS;
        let result = unsafe {
            host_statistics(
                host,
                HOST_CPU_LOAD_INFO,
                raw.as_mut_ptr().cast::<c_int>(),
                &mut count,
            )
        };
        // SAFETY: `host` was returned by `mach_host_self` and is deallocated
        // exactly once here; `mach_task_self_` is this task's send right.
        unsafe {
            let _ = mach_port_deallocate(mach_task_self_, host);
        }
        if result == KERN_SUCCESS && count == CPU_LOAD_INFO_WORDS {
            Some(cpu_times_from_ticks(raw))
        } else {
            None
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn query_loads() -> [Option<u64>; 3] {
        let mut raw = [0.0f64; 3];
        let count = unsafe { getloadavg(raw.as_mut_ptr(), 3) };
        if count != 3 {
            return [None; 3];
        }
        convert_loads(raw)
    }

    #[cfg(test)]
    mod tests {
        use super::super::advance_cpu_baseline;
        use super::*;

        #[test]
        fn native_cpu_ticks_use_busy_deltas_and_reset_on_regression() {
            let first = cpu_times_from_ticks([10, 20, 30, 40]);
            assert_eq!(first, CpuTimes { busy: 70, idle: 30 });
            let mut baseline = None;
            assert_eq!(advance_cpu_baseline(&mut baseline, first), None);
            let second = cpu_times_from_ticks([20, 20, 70, 40]);
            assert_eq!(second, CpuTimes { busy: 80, idle: 70 });
            assert_eq!(advance_cpu_baseline(&mut baseline, second), Some(2000));
            let regressed = cpu_times_from_ticks([5, 5, 5, 5]);
            assert_eq!(regressed, CpuTimes { busy: 15, idle: 5 });
            assert_eq!(advance_cpu_baseline(&mut baseline, regressed), None);
            assert_eq!(baseline, Some(regressed));
            let recovered = cpu_times_from_ticks([6, 5, 5, 5]);
            assert_eq!(advance_cpu_baseline(&mut baseline, recovered), Some(10_000));
        }

        #[test]
        fn mac_load_averages_convert_to_hundredths_and_pressure_is_unknown() {
            assert_eq!(load_to_hundredths(0.0), Some(0));
            assert_eq!(load_to_hundredths(0.126), Some(13));
            assert_eq!(load_to_hundredths(1.234), Some(123));
            assert_eq!(load_to_hundredths(10.0), Some(1000));
            assert_eq!(load_to_hundredths(-0.01), None);
            assert_eq!(load_to_hundredths(f64::NAN), None);
            assert_eq!(load_to_hundredths(f64::INFINITY), None);
            assert_eq!(load_to_hundredths(f64::NEG_INFINITY), None);
            assert_eq!(
                convert_loads([0.52, 0.0, 1.23]),
                [Some(52), Some(0), Some(123)]
            );
            assert_eq!(
                convert_loads([f64::NAN, -1.0, f64::INFINITY]),
                [None, None, None]
            );
            assert_eq!(
                assemble(Some(2500), [Some(52), None, Some(123)]),
                vec![
                    "cpu_bp=2500".to_owned(),
                    "load1=52".to_owned(),
                    "load5=unknown".to_owned(),
                    "load15=123".to_owned(),
                    "psi_cpu_bp=unknown".to_owned(),
                    "psi_memory_bp=unknown".to_owned(),
                    "psi_io_bp=unknown".to_owned(),
                ]
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(busy: u128, idle: u128) -> CpuTimes {
        CpuTimes { busy, idle }
    }

    #[test]
    fn cpu_delta_reports_basis_points_and_handles_regressions() {
        let mut baseline = None;
        assert_eq!(advance_cpu_baseline(&mut baseline, times(100, 100)), None);
        assert_eq!(baseline, Some(times(100, 100)));
        assert_eq!(
            advance_cpu_baseline(&mut baseline, times(150, 150)),
            Some(5000)
        );
        assert_eq!(
            advance_cpu_baseline(&mut baseline, times(250, 200)),
            Some(6667)
        );
        assert_eq!(
            advance_cpu_baseline(&mut baseline, times(250, 300)),
            Some(0)
        );
        assert_eq!(
            advance_cpu_baseline(&mut baseline, times(350, 300)),
            Some(10_000)
        );
        assert_eq!(advance_cpu_baseline(&mut baseline, times(350, 300)), None);

        assert_eq!(advance_cpu_baseline(&mut baseline, times(10, 10)), None);
        assert_eq!(baseline, Some(times(10, 10)));
        assert_eq!(advance_cpu_baseline(&mut baseline, times(10, 20)), Some(0));
        assert_eq!(advance_cpu_baseline(&mut baseline, times(20, 10)), None);
        assert_eq!(baseline, Some(times(20, 10)));
        assert_eq!(
            advance_cpu_baseline(&mut baseline, times(30, 10)),
            Some(10_000)
        );
    }

    #[test]
    fn clock_regression_resets_cpu_baseline() {
        let mut meter = Meter {
            last_ms: Some(200),
            cpu: Some(times(10, 10)),
            #[cfg(target_os = "linux")]
            root: None,
        };
        meter.begin(100);
        assert_eq!(meter.last_ms, Some(100));
        assert_eq!(meter.cpu, None);
        meter.cpu = Some(times(20, 20));
        meter.begin(100);
        assert_eq!(meter.cpu, Some(times(20, 20)));
        meter.begin(150);
        assert_eq!(meter.cpu, Some(times(20, 20)));
    }

    #[test]
    fn emits_exact_keys_and_unknown_without_zero_substitution() {
        let out = emit(
            None,
            [Some(52), None, Some(0)],
            [Some(125), None, Some(1234)],
        );
        assert_eq!(
            out,
            vec![
                "cpu_bp=unknown".to_owned(),
                "load1=52".to_owned(),
                "load5=unknown".to_owned(),
                "load15=0".to_owned(),
                "psi_cpu_bp=125".to_owned(),
                "psi_memory_bp=unknown".to_owned(),
                "psi_io_bp=1234".to_owned(),
            ]
        );
        let keys: Vec<&str> = out
            .iter()
            .map(|line| line.split_once('=').unwrap().0)
            .collect();
        assert_eq!(
            keys,
            [
                "cpu_bp",
                "load1",
                "load5",
                "load15",
                "psi_cpu_bp",
                "psi_memory_bp",
                "psi_io_bp",
            ]
        );
        for line in &out {
            let value = line.split_once('=').unwrap().1;
            assert!(value == "unknown" || value.bytes().all(|byte| byte.is_ascii_digit()));
        }
    }
}
