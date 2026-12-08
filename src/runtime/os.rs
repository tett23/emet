//! libc-free OS boundary layer (ADR 0007).
//!
//! - On Linux (`x86_64` and `aarch64`), invokes kernel syscalls directly via
//!   inline assembly (`syscall` / `svc #0`) and resolves ELF64 vDSO symbols
//!   without depending on any `libc` crate.
//! - On macOS (Darwin), uses only the official `/usr/lib/libSystem.B.dylib`
//!   ABI boundary together with async-signal-safe pipe notifications (`SigNote`).

use std::fmt;

/// Raw OS error wrapping a POSIX errno value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsError {
    pub errno: i32,
}

impl fmt::Display for OsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OS error (errno {})", self.errno)
    }
}

impl std::error::Error for OsError {}

const EINTR: i32 = 4;
#[cfg(target_os = "linux")]
const EAGAIN: i32 = 11;
#[cfg(target_os = "macos")]
const EAGAIN: i32 = 35;

/// Parses an ELF64 shared object (such as Linux vDSO mapped via `AT_SYSINFO_EHDR`)
/// and returns the virtual offset of `__vdso_gettimeofday` if present.
#[must_use]
pub fn parse_elf64_vdso_gettimeofday(elf_bytes: &[u8]) -> Option<usize> {
    if elf_bytes.len() < 64 {
        return None;
    }
    if &elf_bytes[0..4] != b"\x7fELF" || elf_bytes[4] != 2 || elf_bytes[5] != 1 {
        return None;
    }
    let e_shoff = read_u64_le(elf_bytes, 40)? as usize;
    let e_shentsize = usize::from(read_u16_le(elf_bytes, 58)?);
    let e_shnum = usize::from(read_u16_le(elf_bytes, 60)?);
    let e_shstrndx = usize::from(read_u16_le(elf_bytes, 62)?);
    if e_shoff == 0 || e_shentsize < 64 || e_shnum == 0 || e_shstrndx >= e_shnum {
        return None;
    }

    let mut dynsym: Option<(usize, usize, usize, usize)> = None;
    let mut shdrs = Vec::with_capacity(e_shnum);
    for idx in 0..e_shnum {
        let off = e_shoff.checked_add(idx.checked_mul(e_shentsize)?)?;
        if off + 64 > elf_bytes.len() {
            return None;
        }
        let sh_type = read_u32_le(elf_bytes, off + 4)?;
        let sh_offset = read_u64_le(elf_bytes, off + 24)? as usize;
        let sh_size = read_u64_le(elf_bytes, off + 32)? as usize;
        let sh_link = read_u32_le(elf_bytes, off + 40)? as usize;
        let sh_entsize = read_u64_le(elf_bytes, off + 56)? as usize;
        shdrs.push((sh_type, sh_offset, sh_size, sh_link, sh_entsize));
        if sh_type == 11 {
            // SHT_DYNSYM
            dynsym = Some((sh_offset, sh_size, sh_link, sh_entsize.max(24)));
        }
    }

    let (sym_off, sym_size, str_idx, entsize) = dynsym?;
    let (_, str_off, str_size, _, _) = *shdrs.get(str_idx)?;
    let str_end = str_off.checked_add(str_size)?;
    if str_end > elf_bytes.len() {
        return None;
    }
    let strtab = &elf_bytes[str_off..str_end];

    let sym_end = sym_off.checked_add(sym_size)?;
    if sym_end > elf_bytes.len() {
        return None;
    }
    let mut cur = sym_off;
    while cur + entsize <= sym_end {
        let st_name = read_u32_le(elf_bytes, cur)? as usize;
        let st_value = read_u64_le(elf_bytes, cur + 8)? as usize;
        if st_name < strtab.len() {
            let name_bytes = &strtab[st_name..];
            let nul = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            if &name_bytes[..nul] == b"__vdso_gettimeofday" && st_value != 0 {
                return Some(st_value);
            }
        }
        cur += entsize;
    }
    None
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let slice: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

/// Linux direct kernel syscall implementation without `libc`.
#[cfg(target_os = "linux")]
pub mod linux {
    use core::arch::asm;

    use super::{EINTR, OsError};

    #[cfg(target_arch = "x86_64")]
    mod nr {
        pub const SYS_READ: usize = 0;
        pub const SYS_WRITE: usize = 1;
        pub const SYS_CLOSE: usize = 3;
        pub const SYS_NANOSLEEP: usize = 35;
        pub const SYS_GETPID: usize = 39;
        pub const SYS_FCNTL: usize = 72;
        pub const SYS_GETTIMEOFDAY: usize = 96;
        pub const SYS_CLOCK_GETTIME: usize = 228;
        pub const SYS_OPENAT: usize = 257;
        pub const SYS_PIPE2: usize = 293;
        pub const SYS_GETRANDOM: usize = 318;
    }

    #[cfg(target_arch = "aarch64")]
    mod nr {
        pub const SYS_FCNTL: usize = 25;
        pub const SYS_OPENAT: usize = 56;
        pub const SYS_CLOSE: usize = 57;
        pub const SYS_PIPE2: usize = 59;
        pub const SYS_READ: usize = 63;
        pub const SYS_WRITE: usize = 64;
        pub const SYS_NANOSLEEP: usize = 101;
        pub const SYS_CLOCK_GETTIME: usize = 113;
        pub const SYS_GETTIMEOFDAY: usize = 169;
        pub const SYS_GETPID: usize = 172;
        pub const SYS_GETRANDOM: usize = 278;
    }

    pub const O_NONBLOCK: usize = 0x800;
    pub const O_CLOEXEC: usize = 0x80000;
    pub const F_SETFL: usize = 4;
    pub const F_SETFD: usize = 2;
    pub const FD_CLOEXEC: usize = 1;
    pub const CLOCK_REALTIME: usize = 0;
    pub const CLOCK_MONOTONIC: usize = 1;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: i64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Timeval {
        pub tv_sec: i64,
        pub tv_usec: i64,
    }

    /// Invokes a 6-argument Linux syscall directly via `syscall` (`x86_64`) or `svc #0` (`aarch64`).
    ///
    /// # Safety
    /// Caller must supply a valid Linux syscall number and kernel-ABI arguments.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn syscall6(
        num: usize,
        a1: usize,
        a2: usize,
        a3: usize,
        a4: usize,
        a5: usize,
        a6: usize,
    ) -> Result<usize, OsError> {
        let ret: isize;
        unsafe {
            asm!(
                "syscall",
                inout("rax") num => ret,
                in("rdi") a1,
                in("rsi") a2,
                in("rdx") a3,
                in("r10") a4,
                in("r8") a5,
                in("r9") a6,
                out("rcx") _,
                out("r11") _,
                options(nostack),
            );
        }
        decode_linux_ret(ret)
    }

    /// Invokes a 6-argument Linux syscall directly via `svc #0` (`aarch64`).
    ///
    /// # Safety
    /// Caller must supply a valid Linux syscall number and kernel-ABI arguments.
    #[cfg(target_arch = "aarch64")]
    pub unsafe fn syscall6(
        num: usize,
        a1: usize,
        a2: usize,
        a3: usize,
        a4: usize,
        a5: usize,
        a6: usize,
    ) -> Result<usize, OsError> {
        let ret: isize;
        unsafe {
            asm!(
                "svc #0",
                in("x8") num,
                inout("x0") a1 => ret,
                in("x1") a2,
                in("x2") a3,
                in("x3") a4,
                in("x4") a5,
                in("x5") a6,
                options(nostack),
            );
        }
        decode_linux_ret(ret)
    }

    #[inline]
    fn decode_linux_ret(ret: isize) -> Result<usize, OsError> {
        if (-4095..=-1).contains(&ret) {
            Err(OsError {
                errno: (-ret) as i32,
            })
        } else {
            Ok(ret as usize)
        }
    }

    fn retry_eintr(mut f: impl FnMut() -> Result<usize, OsError>) -> Result<usize, OsError> {
        loop {
            match f() {
                Err(e) if e.errno == EINTR => continue,
                other => return other,
            }
        }
    }

    /// Returns the current process ID via direct `SYS_GETPID`.
    pub fn getpid() -> Result<u32, OsError> {
        let pid = unsafe { syscall6(nr::SYS_GETPID, 0, 0, 0, 0, 0, 0) }?;
        Ok(pid as u32)
    }

    /// Creates a pipe pair `(read_fd, write_fd)` via direct `SYS_PIPE2`.
    pub fn pipe2(flags: usize) -> Result<(i32, i32), OsError> {
        let mut fds = [0i32; 2];
        unsafe { syscall6(nr::SYS_PIPE2, fds.as_mut_ptr() as usize, flags, 0, 0, 0, 0) }?;
        Ok((fds[0], fds[1]))
    }

    /// Reads bytes from `fd` via direct `SYS_READ`, retrying on `EINTR`.
    pub fn read_fd(fd: i32, buf: &mut [u8]) -> Result<usize, OsError> {
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_READ,
                fd as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                0,
                0,
                0,
            )
        })
    }

    /// Writes bytes to `fd` via direct `SYS_WRITE`, retrying on `EINTR`.
    pub fn write_fd(fd: i32, buf: &[u8]) -> Result<usize, OsError> {
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_WRITE,
                fd as usize,
                buf.as_ptr() as usize,
                buf.len(),
                0,
                0,
                0,
            )
        })
    }

    /// Closes `fd` via direct `SYS_CLOSE`.
    pub fn close_fd(fd: i32) -> Result<(), OsError> {
        unsafe { syscall6(nr::SYS_CLOSE, fd as usize, 0, 0, 0, 0, 0) }?;
        Ok(())
    }

    /// Opens a NUL-terminated path relative to `dirfd` via direct `SYS_OPENAT`.
    pub fn openat(dirfd: isize, c_path: &[u8], flags: usize, mode: usize) -> Result<i32, OsError> {
        if !c_path.ends_with(&[0]) {
            return Err(OsError { errno: 22 });
        }
        let fd = retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_OPENAT,
                dirfd as usize,
                c_path.as_ptr() as usize,
                flags,
                mode,
                0,
                0,
            )
        })?;
        Ok(fd as i32)
    }

    /// Sets `FD_CLOEXEC` / `O_NONBLOCK` on `fd` via direct `SYS_FCNTL`.
    pub fn fcntl(fd: i32, cmd: usize, arg: usize) -> Result<usize, OsError> {
        unsafe { syscall6(nr::SYS_FCNTL, fd as usize, cmd, arg, 0, 0, 0) }
    }

    /// Reads `CLOCK_MONOTONIC` nanoseconds via direct `SYS_CLOCK_GETTIME`.
    pub fn clock_gettime_monotonic() -> Result<u64, OsError> {
        let mut ts = Timespec::default();
        unsafe {
            syscall6(
                nr::SYS_CLOCK_GETTIME,
                CLOCK_MONOTONIC,
                (&raw mut ts) as usize,
                0,
                0,
                0,
                0,
            )
        }?;
        Ok((ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64))
    }

    /// Reads `CLOCK_REALTIME` seconds via direct `SYS_CLOCK_GETTIME` with `SYS_GETTIMEOFDAY` fallback.
    pub fn wall_time_secs() -> Result<i64, OsError> {
        let mut ts = Timespec::default();
        if unsafe {
            syscall6(
                nr::SYS_CLOCK_GETTIME,
                CLOCK_REALTIME,
                (&raw mut ts) as usize,
                0,
                0,
                0,
                0,
            )
        }
        .is_ok()
        {
            return Ok(ts.tv_sec);
        }
        let mut tv = Timeval::default();
        unsafe { syscall6(nr::SYS_GETTIMEOFDAY, (&raw mut tv) as usize, 0, 0, 0, 0, 0) }?;
        Ok(tv.tv_sec)
    }

    /// Fills `buf` with kernel entropy via direct `SYS_GETRANDOM`.
    pub fn getrandom(buf: &mut [u8]) -> Result<(), OsError> {
        let mut offset = 0usize;
        while offset < buf.len() {
            let n = retry_eintr(|| unsafe {
                syscall6(
                    nr::SYS_GETRANDOM,
                    buf[offset..].as_mut_ptr() as usize,
                    buf.len() - offset,
                    0,
                    0,
                    0,
                    0,
                )
            })?;
            offset += n;
        }
        Ok(())
    }

    /// Sleeps for `ms` milliseconds via direct `SYS_NANOSLEEP`.
    pub fn nanosleep_ms(ms: u64) -> Result<(), OsError> {
        let req = Timespec {
            tv_sec: (ms / 1000) as i64,
            tv_nsec: ((ms % 1000) * 1_000_000) as i64,
        };
        let mut rem = Timespec::default();
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_NANOSLEEP,
                (&raw const req) as usize,
                (&raw mut rem) as usize,
                0,
                0,
                0,
                0,
            )
        })?;
        Ok(())
    }
}

/// Thin Darwin `/usr/lib/libSystem.B.dylib` ABI boundary (ADR 0007).
#[cfg(target_os = "macos")]
pub mod darwin {
    use super::{EINTR, OsError};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: i64,
    }

    pub const F_GETFL: i32 = 3;
    pub const F_SETFL: i32 = 4;
    pub const F_SETFD: i32 = 2;
    pub const FD_CLOEXEC: i32 = 1;
    pub const O_NONBLOCK: i32 = 0x0004;
    pub const CLOCK_REALTIME: i32 = 0;
    pub const CLOCK_MONOTONIC: i32 = 6;

    #[link(name = "System")]
    unsafe extern "C" {
        fn getpid() -> i32;
        fn pipe(fds: *mut i32) -> i32;
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        fn arc4random_buf(buf: *mut u8, nbytes: usize);
        fn nanosleep(rqtp: *const Timespec, rmtp: *mut Timespec) -> i32;
        fn __error() -> *mut i32;
    }

    #[inline]
    fn last_errno() -> i32 {
        unsafe { *__error() }
    }

    pub fn current_pid() -> u32 {
        unsafe { getpid() as u32 }
    }

    pub fn pipe_nonblocking_cloexec() -> Result<(i32, i32), OsError> {
        let mut fds = [0i32; 2];
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        for fd in fds {
            let _ = unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
            let flags = unsafe { fcntl(fd, F_GETFL, 0) };
            if flags >= 0 {
                let _ = unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) };
            }
        }
        Ok((fds[0], fds[1]))
    }

    pub fn read_fd(fd: i32, buf: &mut [u8]) -> Result<usize, OsError> {
        loop {
            let n = unsafe { read(fd, buf.as_mut_ptr().cast::<core::ffi::c_void>(), buf.len()) };
            if n < 0 {
                let e = last_errno();
                if e == EINTR {
                    continue;
                }
                return Err(OsError { errno: e });
            }
            return Ok(n as usize);
        }
    }

    pub fn write_fd(fd: i32, buf: &[u8]) -> Result<usize, OsError> {
        loop {
            let n = unsafe { write(fd, buf.as_ptr().cast::<core::ffi::c_void>(), buf.len()) };
            if n < 0 {
                let e = last_errno();
                if e == EINTR {
                    continue;
                }
                return Err(OsError { errno: e });
            }
            return Ok(n as usize);
        }
    }

    pub fn close_fd(fd: i32) {
        let _ = unsafe { close(fd) };
    }

    pub fn monotonic_nanos() -> Result<u64, OsError> {
        let mut ts = Timespec::default();
        if unsafe { clock_gettime(CLOCK_MONOTONIC, &raw mut ts) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        Ok((ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64))
    }

    pub fn wall_time_secs() -> Result<i64, OsError> {
        let mut ts = Timespec::default();
        if unsafe { clock_gettime(CLOCK_REALTIME, &raw mut ts) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        Ok(ts.tv_sec)
    }

    pub fn random_bytes(buf: &mut [u8]) {
        unsafe { arc4random_buf(buf.as_mut_ptr(), buf.len()) };
    }

    pub fn sleep_ms(ms: u64) -> Result<(), OsError> {
        let req = Timespec {
            tv_sec: (ms / 1000) as i64,
            tv_nsec: ((ms % 1000) * 1_000_000) as i64,
        };
        let mut rem = Timespec::default();
        loop {
            if unsafe { nanosleep(&raw const req, &raw mut rem) } == 0 {
                return Ok(());
            }
            let e = last_errno();
            if e != EINTR {
                return Err(OsError { errno: e });
            }
        }
    }
}

/// Async-signal-safe pipe notification primitive modeled after Go's `sigNote`.
pub struct SigNote {
    read_fd: i32,
    write_fd: i32,
}

impl SigNote {
    /// Allocates a non-blocking, close-on-exec pipe pair for signal-safe wakeups.
    pub fn new() -> Result<Self, OsError> {
        #[cfg(target_os = "linux")]
        {
            let (rfd, wfd) = linux::pipe2(linux::O_NONBLOCK | linux::O_CLOEXEC)?;
            Ok(Self {
                read_fd: rfd,
                write_fd: wfd,
            })
        }
        #[cfg(target_os = "macos")]
        {
            let (rfd, wfd) = darwin::pipe_nonblocking_cloexec()?;
            Ok(Self {
                read_fd: rfd,
                write_fd: wfd,
            })
        }
    }

    /// Sends a wakeup byte without allocating or locking (`EINTR`/`EAGAIN` safe).
    pub fn wake(&self) -> Result<(), OsError> {
        let byte = [1u8; 1];
        #[cfg(target_os = "linux")]
        let res = linux::write_fd(self.write_fd, &byte);
        #[cfg(target_os = "macos")]
        let res = darwin::write_fd(self.write_fd, &byte);
        match res {
            Ok(_) => Ok(()),
            Err(e) if e.errno == EAGAIN => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Drains pending notification bytes and returns `true` if at least one byte was present.
    pub fn try_wait(&self) -> Result<bool, OsError> {
        let mut buf = [0u8; 64];
        let mut signaled = false;
        loop {
            #[cfg(target_os = "linux")]
            let res = linux::read_fd(self.read_fd, &mut buf);
            #[cfg(target_os = "macos")]
            let res = darwin::read_fd(self.read_fd, &mut buf);
            match res {
                Ok(0) => return Ok(signaled),
                Ok(_) => signaled = true,
                Err(e) if e.errno == EAGAIN => return Ok(signaled),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for SigNote {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let _ = linux::close_fd(self.read_fd);
            let _ = linux::close_fd(self.write_fd);
        }
        #[cfg(target_os = "macos")]
        {
            darwin::close_fd(self.read_fd);
            darwin::close_fd(self.write_fd);
        }
    }
}

/// Returns the current process ID.
pub fn pid() -> Result<u32, OsError> {
    #[cfg(target_os = "linux")]
    {
        linux::getpid()
    }
    #[cfg(target_os = "macos")]
    {
        Ok(darwin::current_pid())
    }
}

/// Returns a monotonic clock timestamp in nanoseconds.
pub fn monotonic_nanos() -> Result<u64, OsError> {
    #[cfg(target_os = "linux")]
    {
        linux::clock_gettime_monotonic()
    }
    #[cfg(target_os = "macos")]
    {
        darwin::monotonic_nanos()
    }
}

/// Returns wall-clock UNIX epoch seconds.
pub fn wall_time_secs() -> Result<i64, OsError> {
    #[cfg(target_os = "linux")]
    {
        linux::wall_time_secs()
    }
    #[cfg(target_os = "macos")]
    {
        darwin::wall_time_secs()
    }
}

/// Fills `buf` with cryptographically secure OS entropy.
pub fn random_bytes(buf: &mut [u8]) -> Result<(), OsError> {
    #[cfg(target_os = "linux")]
    {
        linux::getrandom(buf)
    }
    #[cfg(target_os = "macos")]
    {
        darwin::random_bytes(buf);
        Ok(())
    }
}

/// Sleeps for `ms` milliseconds.
pub fn sleep_ms(ms: u64) -> Result<(), OsError> {
    #[cfg(target_os = "linux")]
    {
        linux::nanosleep_ms(ms)
    }
    #[cfg(target_os = "macos")]
    {
        darwin::sleep_ms(ms)
    }
}
