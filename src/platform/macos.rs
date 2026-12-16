//! Native macOS sampler.
//!
//! Physical memory comes from `hw.memsize`, page counts and swap-out counters
//! come from `host_statistics64(HOST_VM_INFO64)`, and kernel memory-pressure
//! transitions arrive through a libdispatch memory-pressure source. No shell
//! commands are used and no Linux swap floor or synthetic PSI is applied.
//!
//! Reclaimable accounting is deliberately conservative. `free_count` already
//! includes speculative pages according to the kernel header, so speculative
//! pages are not added again. Purgeable pages may overlap other categories and
//! are not credited separately. Only free and inactive pages are available to
//! admission; the physical footprint of the compressor is reported but not
//! credited, and logical uncompressed pages held by the compressor are never
//! treated as reclaimable capacity.

use std::ffi::{c_int, c_void};
use std::mem::{offset_of, size_of};
use std::ptr::{addr_of, from_mut, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

use super::{Reading, Sampler};
use crate::policy::Sample;

// ---------------------------------------------------------------------------
// Public sampler
// ---------------------------------------------------------------------------

/// One long-lived macOS sampler. `read` requires `&mut self`, so host port and
/// notification state are accessed serially.
pub struct Monitor {
    host_port: u32,
    pressure: Option<PressureHandle>,
    tracker: PressureTracker,
}

// SAFETY: Monitor owns its mach host port and the dispatch source plus its
// atomic pressure context exclusively. libdispatch sources may be created and
// cancelled from any thread, the context is only touched atomically by the
// event handler, and `Sampler::read` takes `&mut self`, so moving the monitor
// between threads transfers sole ownership without aliasing.
unsafe impl Send for Monitor {}

impl Monitor {
    /// Create a monitor. `swap_floor_bytes` exists only for the shared
    /// `Sampler` interface; macOS applies no Linux swap floor and the value is
    /// ignored.
    pub fn new(swap_floor_bytes: u64) -> Self {
        let _ = swap_floor_bytes;
        // SAFETY: `mach_host_self` takes no arguments and returns a send right
        // to the host port. The port is retained in `Monitor` and deallocated
        // in `Drop`.
        let host_port = unsafe { mach_host_self() };
        Self {
            host_port,
            pressure: PressureHandle::new(),
            tracker: PressureTracker::default(),
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if self.host_port != 0 {
            // SAFETY: `host_port` was returned by `mach_host_self` and is
            // deallocated exactly once here. `mach_task_self_` is the current
            // task's send right exported by libSystem.
            unsafe {
                let _ = mach_port_deallocate(mach_task_self_, self.host_port);
            }
        }
    }
}

impl Sampler for Monitor {
    fn new(swap_floor_bytes: u64) -> Self {
        Monitor::new(swap_floor_bytes)
    }

    fn read(&mut self, now_ms: u64) -> Reading {
        let mut diagnostics: Vec<&'static str> = Vec::new();
        let mut degraded = false;
        let mut missing_required = false;

        let page_size = match query_page_size() {
            Some(size) => size,
            None => {
                missing_required = true;
                diagnostics.push("page_size_unavailable");
                0
            }
        };
        let total = match query_total_memory() {
            Some(bytes) => bytes,
            None => {
                missing_required = true;
                diagnostics.push("physical_memory_unavailable");
                0
            }
        };
        let counters = match query_vm_counters(self.host_port) {
            Some(counters) => counters,
            None => {
                missing_required = true;
                diagnostics.push("vm_statistics_unavailable");
                VmCounters::default()
            }
        };

        let notified = self.pressure.as_ref().map(PressureHandle::level);
        let sysctl_level = if notified == Some(LEVEL_UNKNOWN) {
            query_sysctl_pressure_level()
        } else {
            None
        };
        let (notified_level, pressure_error) = match resolve_pressure_level(notified, sysctl_level)
        {
            Ok(level) => (level, None),
            Err(code) => (LEVEL_UNKNOWN, Some(code)),
        };
        if let Some(code) = pressure_error {
            degraded = true;
            diagnostics.push(code);
        }

        if missing_required {
            return Reading {
                sample: None,
                degraded: true,
                diagnostics,
            };
        }

        let accounting = match account_memory(counters, page_size, total) {
            Some(accounting) => accounting,
            None => {
                diagnostics.push("memory_accounting_invalid");
                return Reading {
                    sample: None,
                    degraded: true,
                    diagnostics,
                };
            }
        };

        let observation =
            self.tracker
                .observe(now_ms, counters.swapouts_pages, page_size, notified_level);
        if observation.clock_regressed {
            degraded = true;
            diagnostics.push("clock_regression");
        }
        if observation.counter_regressed {
            degraded = true;
            diagnostics.push("swap_counter_regressed");
        }

        // `observation.closed` is already fail-closed for warning, critical and
        // uninitialized notification levels.
        let pressure_closed = observation.closed;

        Reading {
            sample: Some(Sample {
                measured_ms: now_ms,
                total: accounting.total,
                available: accounting.available,
                // macOS has no cgroup ancestor limits; do not claim any.
                ancestor_free: None,
                pressure_closed,
            }),
            degraded,
            diagnostics,
        }
    }
}

// ---------------------------------------------------------------------------
// Conservative memory accounting (pure, unit tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VmCounters {
    free_pages: u64,
    inactive_pages: u64,
    compressor_pages: u64,
    swapouts_pages: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Accounting {
    total: u64,
    free: u64,
    reclaimable: u64,
    compressed: u64,
    available: u64,
}

/// Account physical memory conservatively.
///
/// Available capacity is free plus inactive pages. Speculative pages are
/// already part of `free_count` per `vm_statistics.h`; purgeable pages are not
/// added because they can overlap other categories. Compressor pages occupy
/// physical memory and are excluded from available capacity, and no credit is
/// taken for the larger uncompressed logical size or for possible future
/// compression. Any value that cannot fit inside physical memory is rejected
/// so the caller fails closed instead of emitting an impossible sample.
fn account_memory(counters: VmCounters, page_size: u64, total: u64) -> Option<Accounting> {
    if page_size == 0 || total == 0 {
        return None;
    }
    let page_size = u128::from(page_size);
    let total_u128 = u128::from(total);

    let free = u128::from(counters.free_pages) * page_size;
    let reclaimable = u128::from(counters.inactive_pages) * page_size;
    let compressed = u128::from(counters.compressor_pages) * page_size;
    let available = free.checked_add(reclaimable)?;

    if free > total_u128 || compressed > total_u128 || available > total_u128 {
        return None;
    }

    Some(Accounting {
        total,
        free: u64::try_from(free).ok()?,
        reclaimable: u64::try_from(reclaimable).ok()?,
        compressed: u64::try_from(compressed).ok()?,
        available: u64::try_from(available).ok()?,
    })
}

// ---------------------------------------------------------------------------
// Swap activity and pressure hysteresis (pure, unit tested)
// ---------------------------------------------------------------------------

const MIB: u64 = 1024 * 1024;

/// Swap-out rate at or above which pressure closes: 8 MiB/s.
const SWAP_CLOSE_BYTES_PER_SEC: u64 = 8 * MIB;
/// Swap-out rate strictly below which recovery is possible: 1 MiB/s.
const SWAP_RECOVER_BYTES_PER_SEC: u64 = MIB;
/// The high swap-out rate must be sustained for 5 seconds.
const SWAP_CLOSE_SUSTAIN_MS: u64 = 5_000;
/// Calm swap-out activity must be sustained for 30 seconds.
const SWAP_RECOVER_SUSTAIN_MS: u64 = 30_000;

const LEVEL_NORMAL: u8 = 0;
const LEVEL_WARNING: u8 = 1;
const LEVEL_CRITICAL: u8 = 2;
const LEVEL_UNKNOWN: u8 = u8::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressureObservation {
    closed: bool,
    swap_bytes_per_sec: u64,
    clock_regressed: bool,
    counter_regressed: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct PressureTracker {
    closed: bool,
    last_sample_ms: Option<u64>,
    last_swapouts_pages: Option<u64>,
    high_since_ms: Option<u64>,
    calm_since_ms: Option<u64>,
}

impl PressureTracker {
    /// Advance pressure state using the caller's monotonic clock.
    ///
    /// Notification warning, critical, or unknown closes pressure immediately.
    /// Even after notifications return to normal, swap-out activity must stay
    /// strictly below 1 MiB/s for 30 seconds before pressure reopens. Reading
    /// gaps preserve an already running window because the swap-out counter is
    /// cumulative and the measured delta covers the full gap. A regressed
    /// clock or counter breaks open sustain windows and never opens a closed
    /// state.
    fn observe(
        &mut self,
        now_ms: u64,
        swapouts_pages: u64,
        page_size: u64,
        notified_level: u8,
    ) -> PressureObservation {
        let mut clock_regressed = false;
        let mut counter_regressed = false;
        let mut swap_bytes_per_sec = 0u64;
        let mut skip_thresholds = false;

        if let (Some(last_ms), Some(last_pages)) = (self.last_sample_ms, self.last_swapouts_pages) {
            if now_ms <= last_ms {
                clock_regressed = true;
                skip_thresholds = true;
            } else if swapouts_pages < last_pages {
                counter_regressed = true;
                skip_thresholds = true;
            } else if page_size != 0 {
                let elapsed_ms = now_ms - last_ms;
                let delta_pages = swapouts_pages - last_pages;
                let delta_bytes = u128::from(delta_pages) * u128::from(page_size);
                let rate = delta_bytes
                    .saturating_mul(1_000)
                    .checked_div(u128::from(elapsed_ms))
                    .unwrap_or(0);
                swap_bytes_per_sec = u64::try_from(rate).unwrap_or(u64::MAX);
            }
        }

        self.last_sample_ms = Some(now_ms);
        self.last_swapouts_pages = Some(swapouts_pages);

        let notified_closed = notified_level != LEVEL_NORMAL;

        if skip_thresholds {
            // The interval is unusable for sustain evidence. Never recover on
            // uncertainty; a warning, critical, or unknown notification still
            // closes immediately and retain `closed` otherwise.
            if notified_closed {
                self.closed = true;
            }
            self.high_since_ms = None;
            self.calm_since_ms = None;
        } else if notified_closed {
            // Kernel notification is authoritative and closes immediately.
            self.closed = true;
            self.high_since_ms = None;
            self.calm_since_ms = None;
        } else if swap_bytes_per_sec >= SWAP_CLOSE_BYTES_PER_SEC {
            self.calm_since_ms = None;
            if self.closed {
                self.high_since_ms = None;
            } else {
                let since = *self.high_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= SWAP_CLOSE_SUSTAIN_MS {
                    self.closed = true;
                    self.high_since_ms = None;
                }
            }
        } else if swap_bytes_per_sec < SWAP_RECOVER_BYTES_PER_SEC {
            self.high_since_ms = None;
            if self.closed {
                let since = *self.calm_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= SWAP_RECOVER_SUSTAIN_MS {
                    self.closed = false;
                    self.calm_since_ms = None;
                }
            }
        } else {
            // Between recovery and closure thresholds: hold current state and
            // break both sustain windows.
            self.high_since_ms = None;
            self.calm_since_ms = None;
        }

        PressureObservation {
            closed: self.closed,
            swap_bytes_per_sec,
            clock_regressed,
            counter_regressed,
        }
    }
}

// ---------------------------------------------------------------------------
// libdispatch memory pressure notifications
// ---------------------------------------------------------------------------

const MEMORY_PRESSURE_NORMAL: usize = 0x01;
const MEMORY_PRESSURE_WARN: usize = 0x02;
const MEMORY_PRESSURE_CRITICAL: usize = 0x04;
const MEMORY_PRESSURE_MASK: usize =
    MEMORY_PRESSURE_NORMAL | MEMORY_PRESSURE_WARN | MEMORY_PRESSURE_CRITICAL;

const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;

struct PressureContext {
    level: AtomicU8,
    source: AtomicPtr<c_void>,
}

struct PressureHandle {
    source: *mut c_void,
    context: *mut PressureContext,
}

impl PressureHandle {
    fn new() -> Option<Self> {
        // SAFETY: Ownership of the boxed context is transferred to the
        // dispatch source. It is reclaimed exactly once by
        // `pressure_cancel_handler`, which libdispatch runs after cancellation
        // and after any in-flight event handler has finished.
        let context = Box::into_raw(Box::new(PressureContext {
            level: AtomicU8::new(LEVEL_UNKNOWN),
            source: AtomicPtr::new(null_mut()),
        }));

        // SAFETY: `dispatch_get_global_queue` returns a process-wide queue
        // valid for the process lifetime.
        let queue = unsafe { dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0) };
        // SAFETY: `_dispatch_source_type_memorypressure` is the libdispatch
        // memory-pressure source type. Handle 0 and the event mask match the
        // public DISPATCH_SOURCE_TYPE_MEMORYPRESSURE contract.
        let source = unsafe {
            dispatch_source_create(
                addr_of!(_dispatch_source_type_memorypressure),
                0,
                MEMORY_PRESSURE_MASK,
                queue,
            )
        };
        if source.is_null() {
            // SAFETY: No dispatch source owns the context when creation fails,
            // so reclaim the allocation here.
            unsafe {
                drop(Box::from_raw(context));
            }
            return None;
        }

        // SAFETY: `source` is a live dispatch source created above and
        // `context` stays alive until the cancel handler runs. The source
        // pointer is stored in the context before `dispatch_resume`, so the
        // event handler cannot observe an uninitialized pointer. Handlers are
        // plain `extern "C"` functions, matching `dispatch_function_t`.
        unsafe {
            dispatch_set_context(source, context.cast());
            dispatch_source_set_event_handler_f(source, Some(pressure_event_handler));
            dispatch_source_set_cancel_handler_f(source, Some(pressure_cancel_handler));
            (*context).source.store(source, Ordering::Release);
            dispatch_resume(source);
        }

        Some(Self { source, context })
    }

    fn level(&self) -> u8 {
        // SAFETY: `context` remains allocated until `PressureHandle::drop`
        // cancels the source and libdispatch invokes the cancel handler. This
        // method takes `&self`, so it cannot be called after drop begins.
        unsafe { (*self.context).level.load(Ordering::Acquire) }
    }
}

impl Drop for PressureHandle {
    fn drop(&mut self) {
        if !self.source.is_null() {
            // SAFETY: `source` is the live dispatch source created in
            // `PressureHandle::new` and has not been cancelled or released
            // before. Cancellation stops future events; the cancel handler
            // reclaims the boxed context. `dispatch_release` balances the
            // create reference. Neither call touches the context afterwards.
            unsafe {
                dispatch_source_cancel(self.source);
                dispatch_release(self.source);
            }
        }
    }
}

extern "C" fn pressure_event_handler(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: libdispatch passes the context registered in `PressureHandle::new`.
    // The allocation stays alive until the cancel handler runs, and libdispatch
    // guarantees the cancel handler runs after in-flight event handlers finish.
    let context = unsafe { &*(context.cast::<PressureContext>()) };
    let source = context.source.load(Ordering::Acquire);
    if source.is_null() {
        return;
    }
    // SAFETY: `source` is a live dispatch source until cancellation; the event
    // handler runs only while the source is active.
    let data = unsafe { dispatch_source_get_data(source) };
    let level = if data & MEMORY_PRESSURE_CRITICAL != 0 {
        LEVEL_CRITICAL
    } else if data & MEMORY_PRESSURE_WARN != 0 {
        LEVEL_WARNING
    } else if data & MEMORY_PRESSURE_NORMAL != 0 {
        LEVEL_NORMAL
    } else {
        return;
    };
    context.level.store(level, Ordering::Release);
}

extern "C" fn pressure_cancel_handler(context: *mut c_void) {
    if !context.is_null() {
        // SAFETY: `context` came from `Box::into_raw` in `PressureHandle::new`
        // and is reclaimed exactly once here after source cancellation. The
        // matching `PressureHandle::drop` only calls cancel/release.
        unsafe {
            drop(Box::from_raw(context.cast::<PressureContext>()));
        }
    }
}

// ---------------------------------------------------------------------------
// Native system calls
// ---------------------------------------------------------------------------

const KERN_SUCCESS: c_int = 0;
const HOST_VM_INFO64: c_int = 4;

/// `vm_statistics64` from `mach/vm_statistics.h` (revision 2 layout).
#[repr(C)]
#[allow(dead_code)]
struct VmStatistics64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
    swapped_count: u64,
}

#[repr(C)]
struct DispatchSourceType {
    _private: [u8; 0],
}

#[link(name = "System")]
unsafe extern "C" {
    fn mach_host_self() -> u32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, name: u32) -> c_int;
    fn host_statistics64(
        host: u32,
        flavor: c_int,
        host_info_out: *mut c_int,
        host_info_out_count: *mut u32,
    ) -> c_int;

    static _dispatch_source_type_memorypressure: DispatchSourceType;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
    fn dispatch_source_create(
        source_type: *const DispatchSourceType,
        handle: usize,
        mask: usize,
        queue: *mut c_void,
    ) -> *mut c_void;
    fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: *mut c_void,
        handler: Option<extern "C" fn(*mut c_void)>,
    );
    fn dispatch_source_set_cancel_handler_f(
        source: *mut c_void,
        handler: Option<extern "C" fn(*mut c_void)>,
    );
    fn dispatch_source_get_data(source: *mut c_void) -> usize;
    fn dispatch_resume(object: *mut c_void);
    fn dispatch_source_cancel(source: *mut c_void);
    fn dispatch_release(object: *mut c_void);
}

fn query_page_size() -> Option<u64> {
    // SAFETY: `sysconf(_SC_PAGESIZE)` is a read-only libc query with no
    // pointers or process state to maintain.
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if value > 0 {
        u64::try_from(value).ok()
    } else {
        None
    }
}

fn map_sysctl_pressure_level(raw: c_int) -> u8 {
    match raw {
        1 => LEVEL_NORMAL,
        2 => LEVEL_WARNING,
        4 => LEVEL_CRITICAL,
        _ => LEVEL_UNKNOWN,
    }
}

/// Resolve the effective pressure level. A known dispatch notification wins.
/// An unknown notification level falls back to the read-only kernel sysctl; an
/// unavailable or unrecognized sysctl value fails closed as unknown.
fn resolve_pressure_level(
    notified: Option<u8>,
    sysctl_level: Option<u8>,
) -> Result<u8, &'static str> {
    match notified {
        None => Err("pressure_notifications_unavailable"),
        Some(LEVEL_UNKNOWN) => match sysctl_level {
            Some(level) if level != LEVEL_UNKNOWN => Ok(level),
            _ => Err("memory_pressure_unavailable"),
        },
        Some(level) => Ok(level),
    }
}

fn query_sysctl_pressure_level() -> Option<u8> {
    let mut raw: c_int = 0;
    let mut length = size_of::<c_int>();
    // SAFETY: The sysctl name is a NUL-terminated C string literal, the output
    // pointer references a writable c_int with matching length, and no new
    // value is supplied. The sysctl is read-only.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            from_mut(&mut raw).cast::<c_void>(),
            &mut length,
            null_mut(),
            0,
        )
    };
    if result == 0 && length == size_of::<c_int>() {
        Some(map_sysctl_pressure_level(raw))
    } else {
        None
    }
}

fn query_total_memory() -> Option<u64> {
    let mut total: u64 = 0;
    let mut length = size_of::<u64>();
    // SAFETY: The sysctl name is a NUL-terminated C string literal, the output
    // pointer references a writable u64 and matching length, and no new value
    // is supplied.
    let result = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            from_mut(&mut total).cast::<c_void>(),
            &mut length,
            null_mut(),
            0,
        )
    };
    if result == 0 && length == size_of::<u64>() && total > 0 {
        Some(total)
    } else {
        None
    }
}

/// Number of 32-bit words required to cover `vm_statistics64` through
/// `compressor_page_count`, the last field this sampler consumes.
const VM_STATS_MIN_WORDS: u32 =
    (offset_of!(VmStatistics64, compressor_page_count) / size_of::<u32>() + 1) as u32;

fn vm_stats_word_count_sufficient(count: u32) -> bool {
    count >= VM_STATS_MIN_WORDS
}

fn query_vm_counters(host_port: u32) -> Option<VmCounters> {
    let mut raw = std::mem::MaybeUninit::<VmStatistics64>::zeroed();
    let expected_words = (size_of::<VmStatistics64>() / size_of::<u32>()) as u32;
    let mut count = expected_words;
    // SAFETY: `host_port` is a valid host port owned by `Monitor`;
    // `host_statistics64` writes at most `count` 32-bit words into `raw`, whose
    // allocation is at least that size. The flavor and word count match
    // HOST_VM_INFO64 / HOST_VM_INFO64_COUNT.
    let result = unsafe {
        host_statistics64(
            host_port,
            HOST_VM_INFO64,
            raw.as_mut_ptr().cast::<c_int>(),
            &mut count,
        )
    };
    if result != KERN_SUCCESS || !vm_stats_word_count_sufficient(count) {
        return None;
    }
    // SAFETY: `raw` was zero-initialized (so every byte is initialized) and the
    // kernel initialized at least `VM_STATS_MIN_WORDS` words, covering every
    // field read below through `compressor_page_count`.
    let raw = unsafe { raw.assume_init() };
    Some(VmCounters {
        free_pages: u64::from(raw.free_count),
        inactive_pages: u64::from(raw.inactive_count),
        compressor_pages: u64::from(raw.compressor_page_count),
        swapouts_pages: raw.swapouts,
    })
}

// ---------------------------------------------------------------------------
// Synthetic unit tests (pure state only; no live measurements or processes)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 4096;
    const GIB: u64 = 1024 * 1024 * 1024;

    fn counters(free: u64, inactive: u64, compressor: u64, swapouts: u64) -> VmCounters {
        VmCounters {
            free_pages: free,
            inactive_pages: inactive,
            compressor_pages: compressor,
            swapouts_pages: swapouts,
        }
    }

    #[test]
    fn accounting_counts_only_free_and_inactive() {
        let page = 16 * 1024;
        let total = 16 * GIB;
        let result = account_memory(counters(1_000, 2_000, 700, 42), page, total)
            .expect("synthetic accounting must be valid");
        assert_eq!(result.total, total);
        assert_eq!(result.free, 1_000 * page);
        assert_eq!(result.reclaimable, 2_000 * page);
        assert_eq!(result.compressed, 700 * page);
        assert_eq!(result.available, 3_000 * page);
        // Compression footprint is reported but does not inflate availability.
        assert!(result.available < total);
    }

    #[test]
    fn accounting_rejects_missing_or_impossible_values() {
        assert!(account_memory(counters(10, 10, 0, 0), 0, 16 * GIB).is_none());
        assert!(account_memory(counters(10, 10, 0, 0), PAGE, 0).is_none());
        // Available pages exceed physical memory.
        assert!(account_memory(counters(1, 1, 0, 0), 1024, 1024).is_none());
        // Compressor footprint alone exceeds physical memory.
        assert!(account_memory(counters(0, 0, 2, 0), 1024, 1024).is_none());
        // Huge synthetic values fail closed without overflowing.
        assert!(account_memory(counters(1 << 40, 0, 0, 0), 1 << 30, u64::MAX).is_none());
        // Exact fit at the physical limit is accepted.
        let exact = account_memory(counters(1, 0, 0, 0), 1024, 1024).unwrap();
        assert_eq!(exact.available, 1024);
    }

    #[test]
    fn high_swap_rate_closes_after_five_seconds() {
        let mut tracker = PressureTracker::default();
        let baseline = tracker.observe(0, 0, PAGE, LEVEL_NORMAL);
        assert!(!baseline.closed);
        assert_eq!(baseline.swap_bytes_per_sec, 0);

        // 4096 pages over 1 s = 16 MiB/s.
        let first = tracker.observe(1_000, 4_096, PAGE, LEVEL_NORMAL);
        assert_eq!(first.swap_bytes_per_sec, 16 * MIB);
        assert!(!first.closed);

        // Same 16 MiB/s average across the next 5 s; sustain reaches 5 s.
        let closed = tracker.observe(6_000, 4_096 + 5 * 4_096, PAGE, LEVEL_NORMAL);
        assert_eq!(closed.swap_bytes_per_sec, 16 * MIB);
        assert!(closed.closed);
    }

    #[test]
    fn brief_swap_burst_does_not_close() {
        let mut tracker = PressureTracker::default();
        tracker.observe(0, 0, PAGE, LEVEL_NORMAL);
        let burst = tracker.observe(1_000, 4_096, PAGE, LEVEL_NORMAL);
        assert!(!burst.closed);
        let calm = tracker.observe(2_000, 4_096, PAGE, LEVEL_NORMAL);
        assert!(!calm.closed);
        // New burst starts a fresh window rather than extending the old one.
        let restart = tracker.observe(3_000, 8_192, PAGE, LEVEL_NORMAL);
        assert!(!restart.closed);
        let still_short = tracker.observe(5_000, 8_192 + 2 * 4_096, PAGE, LEVEL_NORMAL);
        assert_eq!(still_short.swap_bytes_per_sec, 16 * MIB);
        assert!(!still_short.closed);
    }

    #[test]
    fn recovery_requires_thirty_calm_seconds() {
        let mut tracker = PressureTracker::default();
        let warned = tracker.observe(0, 0, PAGE, LEVEL_WARNING);
        assert!(warned.closed);
        let normal = tracker.observe(1_000, 0, PAGE, LEVEL_NORMAL);
        assert!(normal.closed);
        let almost = tracker.observe(30_999, 0, PAGE, LEVEL_NORMAL);
        assert!(almost.closed);
        let recovered = tracker.observe(31_000, 0, PAGE, LEVEL_NORMAL);
        assert!(!recovered.closed);
    }

    #[test]
    fn mid_band_swap_breaks_recovery_window() {
        let mut tracker = PressureTracker::default();
        assert!(tracker.observe(0, 0, PAGE, LEVEL_WARNING).closed);
        assert!(tracker.observe(1_000, 0, PAGE, LEVEL_NORMAL).closed);

        // 76 MiB over 19 s = 4 MiB/s, between recovery and closure thresholds.
        let mid = tracker.observe(20_000, 19 * 4 * 256, PAGE, LEVEL_NORMAL);
        assert_eq!(mid.swap_bytes_per_sec, 4 * MIB);
        assert!(mid.closed);

        let restart = tracker.observe(21_000, 19 * 4 * 256, PAGE, LEVEL_NORMAL);
        assert!(restart.closed);
        assert!(
            tracker
                .observe(50_999, 19 * 4 * 256, PAGE, LEVEL_NORMAL)
                .closed
        );
        assert!(
            !tracker
                .observe(51_000, 19 * 4 * 256, PAGE, LEVEL_NORMAL)
                .closed
        );
    }

    #[test]
    fn recovery_threshold_is_strict() {
        let mut tracker = PressureTracker::default();
        assert!(tracker.observe(0, 0, PAGE, LEVEL_WARNING).closed);
        // Exactly 1 MiB/s over the interval is not calm.
        let boundary = tracker.observe(1_000, 256, PAGE, LEVEL_NORMAL);
        assert_eq!(boundary.swap_bytes_per_sec, MIB);
        assert!(boundary.closed);
        // Tracker must now observe a fresh 30 s calm window.
        assert!(tracker.observe(2_000, 256, PAGE, LEVEL_NORMAL).closed);
        assert!(tracker.observe(31_999, 256, PAGE, LEVEL_NORMAL).closed);
        assert!(!tracker.observe(32_000, 256, PAGE, LEVEL_NORMAL).closed);
    }

    #[test]
    fn notifications_close_immediately_and_unknown_fails_closed() {
        let mut tracker = PressureTracker::default();
        assert!(!tracker.observe(0, 0, PAGE, LEVEL_NORMAL).closed);
        assert!(tracker.observe(100, 0, PAGE, LEVEL_CRITICAL).closed);
        assert!(tracker.observe(200, 0, PAGE, LEVEL_WARNING).closed);
        // Returning to normal still waits out the calm window.
        assert!(tracker.observe(300, 0, PAGE, LEVEL_NORMAL).closed);
        assert!(tracker.observe(30_299, 0, PAGE, LEVEL_NORMAL).closed);
        assert!(!tracker.observe(30_300, 0, PAGE, LEVEL_NORMAL).closed);

        let mut unknown = PressureTracker::default();
        assert!(unknown.observe(0, 0, PAGE, LEVEL_UNKNOWN).closed);
        assert!(unknown.observe(60_000, 0, PAGE, LEVEL_UNKNOWN).closed);
    }

    #[test]
    fn idle_gap_preserves_stable_windows() {
        let mut close = PressureTracker::default();
        close.observe(0, 0, PAGE, LEVEL_NORMAL);
        close.observe(1_000, 4_096, PAGE, LEVEL_NORMAL);
        // 16 MiB/s average over the 9 s idle gap = 144 MiB = 36_864 pages.
        let across_gap = close.observe(10_000, 4_096 + 36_864, PAGE, LEVEL_NORMAL);
        assert_eq!(across_gap.swap_bytes_per_sec, 16 * MIB);
        assert!(across_gap.closed);

        let mut recover = PressureTracker::default();
        recover.observe(0, 0, PAGE, LEVEL_WARNING);
        recover.observe(1_000, 0, PAGE, LEVEL_NORMAL);
        let across_idle = recover.observe(40_000, 0, PAGE, LEVEL_NORMAL);
        assert!(!across_idle.closed);
    }

    #[test]
    fn clock_regression_never_recovers() {
        let mut open = PressureTracker::default();
        open.observe(5_000, 0, PAGE, LEVEL_NORMAL);
        let regressed = open.observe(4_000, 4_096, PAGE, LEVEL_NORMAL);
        assert!(regressed.clock_regressed);
        assert_eq!(regressed.swap_bytes_per_sec, 0);
        assert!(!regressed.closed);

        let mut closed = PressureTracker::default();
        assert!(closed.observe(5_000, 0, PAGE, LEVEL_WARNING).closed);
        let regressed = closed.observe(4_000, 0, PAGE, LEVEL_NORMAL);
        assert!(regressed.clock_regressed);
        assert!(regressed.closed);
    }

    #[test]
    fn swap_counter_regression_breaks_recovery() {
        let mut tracker = PressureTracker::default();
        assert!(tracker.observe(0, 1_000, PAGE, LEVEL_WARNING).closed);
        let reset = tracker.observe(1_000, 500, PAGE, LEVEL_NORMAL);
        assert!(reset.counter_regressed);
        assert_eq!(reset.swap_bytes_per_sec, 0);
        assert!(reset.closed);
        // Calm window begins only after the reset observation.
        assert!(tracker.observe(2_000, 500, PAGE, LEVEL_NORMAL).closed);
        assert!(tracker.observe(31_999, 500, PAGE, LEVEL_NORMAL).closed);
        assert!(!tracker.observe(32_000, 500, PAGE, LEVEL_NORMAL).closed);
    }

    #[test]
    fn warning_and_unknown_stay_closed_across_regressions() {
        for level in [LEVEL_WARNING, LEVEL_CRITICAL, LEVEL_UNKNOWN] {
            let mut clock = PressureTracker::default();
            assert!(!clock.observe(5_000, 0, PAGE, LEVEL_NORMAL).closed);
            let regressed = clock.observe(4_000, 4_096, PAGE, level);
            assert!(regressed.clock_regressed);
            assert!(regressed.closed);

            let mut counter = PressureTracker::default();
            assert!(!counter.observe(0, 1_000, PAGE, LEVEL_NORMAL).closed);
            let reset = counter.observe(1_000, 500, PAGE, level);
            assert!(reset.counter_regressed);
            assert!(reset.closed);
        }
    }

    #[test]
    fn sysctl_pressure_level_mapping_and_fallback() {
        assert_eq!(map_sysctl_pressure_level(1), LEVEL_NORMAL);
        assert_eq!(map_sysctl_pressure_level(2), LEVEL_WARNING);
        assert_eq!(map_sysctl_pressure_level(4), LEVEL_CRITICAL);
        for raw in [0, 3, 5, -1, c_int::MAX] {
            assert_eq!(map_sysctl_pressure_level(raw), LEVEL_UNKNOWN);
        }

        assert_eq!(
            resolve_pressure_level(Some(LEVEL_WARNING), Some(LEVEL_NORMAL)),
            Ok(LEVEL_WARNING)
        );
        assert_eq!(
            resolve_pressure_level(Some(LEVEL_UNKNOWN), Some(LEVEL_NORMAL)),
            Ok(LEVEL_NORMAL)
        );
        assert_eq!(
            resolve_pressure_level(Some(LEVEL_UNKNOWN), Some(LEVEL_WARNING)),
            Ok(LEVEL_WARNING)
        );
        assert_eq!(
            resolve_pressure_level(Some(LEVEL_UNKNOWN), Some(LEVEL_CRITICAL)),
            Ok(LEVEL_CRITICAL)
        );
        assert_eq!(
            resolve_pressure_level(Some(LEVEL_UNKNOWN), Some(LEVEL_UNKNOWN)),
            Err("memory_pressure_unavailable")
        );
        assert_eq!(
            resolve_pressure_level(Some(LEVEL_UNKNOWN), None),
            Err("memory_pressure_unavailable")
        );
        assert_eq!(
            resolve_pressure_level(None, Some(LEVEL_NORMAL)),
            Err("pressure_notifications_unavailable")
        );
    }

    #[test]
    fn startup_unknown_with_normal_sysctl_does_not_stay_closed() {
        let resolved = resolve_pressure_level(Some(LEVEL_UNKNOWN), Some(LEVEL_NORMAL))
            .expect("recognized sysctl level must resolve");
        let mut tracker = PressureTracker::default();
        // Unknown notification alone closes, but the refreshed normal level
        // must not keep a fresh monitor closed for a full recovery window.
        assert!(!tracker.observe(0, 0, PAGE, resolved).closed);
    }

    #[test]
    fn vm_statistics_accepts_shorter_revision_through_compressor() {
        // Synthetic layout/count check only; no system calls are made.
        assert_eq!(size_of::<VmStatistics64>() % size_of::<u32>(), 0);
        assert_eq!(size_of::<VmStatistics64>(), 160);
        assert_eq!(size_of::<VmStatistics64>() / size_of::<u32>(), 40);
        assert_eq!(offset_of!(VmStatistics64, compressor_page_count), 128);
        assert_eq!(VM_STATS_MIN_WORDS, 33);

        assert!(!vm_stats_word_count_sufficient(0));
        assert!(!vm_stats_word_count_sufficient(32));
        assert!(vm_stats_word_count_sufficient(33));
        // Revision 1 (without swapped_count) and current revision are accepted.
        assert!(vm_stats_word_count_sufficient(38));
        assert!(vm_stats_word_count_sufficient(40));
        assert_eq!(size_of::<DispatchSourceType>(), 0);
    }
}
