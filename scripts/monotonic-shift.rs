//! LD_PRELOAD library for `scripts/test-sleep.sh`: holds `CLOCK_MONOTONIC` back by the time the test instance spent frozen. Android's monotonic clock doesn't count time in suspend, so the engine's timers measure only awake time there; `CLOCK_BOOTTIME` and the wall clock keep running, as on Android.
//!
//! The file named by `SYNCATIVE_TEST_SLEPT` holds the frozen nanoseconds as zero-padded decimal text; `test-sleep.sh` rewrites it only while the process is stopped. Only calls through libc are shifted: the Go runtime reads the clock through the vDSO itself.
//!
//! Build (`scripts/test-instance.sh` does it with `SYNCATIVE_TEST_SLEEP=1`): `rustc --edition 2024 --crate-type cdylib -O -o monotonic-shift.so scripts/monotonic-shift.rs`

use std::{
    ffi::{c_char, c_int, c_long, c_void},
    os::fd::AsRawFd,
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

#[repr(C)]
pub struct Timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

type ClockGettime = unsafe extern "C" fn(c_int, *mut Timespec) -> c_int;

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
}

const RTLD_NEXT: *mut c_void = -1isize as *mut c_void;
const PROT_READ: c_int = 1;
const MAP_SHARED: c_int = 1;
const MAP_FAILED: *mut c_void = -1isize as *mut c_void;
const CLOCK_MONOTONIC: c_int = 1;
const CLOCK_MONOTONIC_RAW: c_int = 4;
const CLOCK_MONOTONIC_COARSE: c_int = 6;
const SLEPT_SIZE: usize = 32;
const NANOS_PER_SEC: i64 = 1_000_000_000;

static REAL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static SLEPT: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());

/// Runs when the library is loaded: maps the file with the frozen time.
#[unsafe(link_section = ".init_array")]
#[used]
static INIT: extern "C" fn() = init;

extern "C" fn init() {
    let Some(path) = std::env::var_os("SYNCATIVE_TEST_SLEPT") else {
        return;
    };
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    // SAFETY: a read-only shared mapping of an open file; it stays valid after the file is closed.
    let map = unsafe { mmap(ptr::null_mut(), SLEPT_SIZE, PROT_READ, MAP_SHARED, file.as_raw_fd(), 0) };
    if map != MAP_FAILED {
        SLEPT.store(map.cast(), Ordering::Release);
    }
}

fn real_clock_gettime() -> ClockGettime {
    let mut real = REAL.load(Ordering::Acquire);
    if real.is_null() {
        // SAFETY: looks up the next definition of a libc function by a NUL-terminated name.
        real = unsafe { dlsym(RTLD_NEXT, c"clock_gettime".as_ptr()) };
        REAL.store(real, Ordering::Release);
    }
    // SAFETY: the symbol is libc's clock_gettime, which has this signature.
    unsafe { std::mem::transmute::<*mut c_void, ClockGettime>(real) }
}

/// The frozen nanoseconds: the leading digits of the mapped file.
fn slept_nanos() -> i64 {
    let slept = SLEPT.load(Ordering::Acquire);
    if slept.is_null() {
        return 0;
    }
    let mut nanos = 0i64;
    for i in 0..SLEPT_SIZE {
        // SAFETY: inside the mapping; volatile, as test-sleep.sh rewrites the file between calls.
        let byte = unsafe { ptr::read_volatile(slept.add(i)) };
        if !byte.is_ascii_digit() {
            break;
        }
        nanos = nanos * 10 + i64::from(byte - b'0');
    }
    nanos
}

/// # Safety
/// `ts` must point to a writable `struct timespec`, as for libc's `clock_gettime`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(clock: c_int, ts: *mut Timespec) -> c_int {
    // SAFETY: forwarded unchanged to libc's clock_gettime.
    let result = unsafe { real_clock_gettime()(clock, ts) };
    if result == 0 && matches!(clock, CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE) {
        // SAFETY: libc just filled it.
        let ts = unsafe { &mut *ts };
        let nanos = ts.tv_sec * NANOS_PER_SEC + i64::from(ts.tv_nsec) - slept_nanos();
        ts.tv_sec = nanos.div_euclid(NANOS_PER_SEC);
        ts.tv_nsec = nanos.rem_euclid(NANOS_PER_SEC) as c_long;
    }
    result
}
