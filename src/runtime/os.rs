//! libc-free OS boundary layer (ADR 0007, ADR 0010).
//!
//! - On Linux (`x86_64` and `aarch64`), invokes kernel syscalls directly via
//!   inline assembly (`syscall` / `svc #0`) and resolves in-memory ELF64 vDSO
//!   symbols (`AT_SYSINFO_EHDR`, `PT_LOAD`, `PT_DYNAMIC`) without depending on `libc`.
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
const EINTR: i32 = 4;
const EIO: i32 = 5;
const EINVAL: i32 = 22;
const EOVERFLOW: i32 = 75;
#[cfg(target_os = "linux")]
const EAGAIN: i32 = 11;
#[cfg(target_os = "macos")]
const EAGAIN: i32 = 35;
#[cfg(any(target_os = "wasi", target_os = "windows"))]
const ENOSYS: i32 = 52;

/// Resolved vDSO function pointers in the current process address space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VdsoSyms {
    pub clock_gettime: usize,
    pub gettimeofday: usize,
}

/// Validates a NUL-terminated C path buffer for `linux::openat`.
pub fn validate_linux_openat_args(c_path: &[u8]) -> Result<(), OsError> {
    if c_path.is_empty() || !c_path.ends_with(&[0]) {
        return Err(OsError { errno: EINVAL });
    }
    if c_path[..c_path.len() - 1].contains(&0) {
        return Err(OsError { errno: EINVAL });
    }
    Ok(())
}

/// Converts a kernel `(tv_sec, tv_nsec)` pair to nanoseconds with overflow checking.
pub fn checked_timespec_nanos(tv_sec: i64, tv_nsec: i64) -> Result<u64, OsError> {
    if tv_sec < 0 || !(0..1_000_000_000).contains(&tv_nsec) {
        return Err(OsError { errno: EINVAL });
    }
    let sec = tv_sec as u64;
    let nsec = tv_nsec as u64;
    sec.checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(nsec))
        .ok_or(OsError { errno: EOVERFLOW })
}

/// Fills `buf` via `read_chunk`, failing immediately if a chunk returns `0` bytes.
pub fn fill_random_with(
    buf: &mut [u8],
    mut read_chunk: impl FnMut(&mut [u8]) -> Result<usize, OsError>,
) -> Result<(), OsError> {
    let mut offset = 0usize;
    while offset < buf.len() {
        let n = read_chunk(&mut buf[offset..])?;
        if n == 0 || n > buf.len() - offset {
            return Err(OsError { errno: EIO });
        }
        offset += n;
    }
    Ok(())
}

/// Computes the classic SysV ELF symbol hash.
#[must_use]
fn elf_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in name {
        h = (h << 4).wrapping_add(u32::from(b));
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

/// Computes the GNU ELF symbol hash (`DT_GNU_HASH`).
#[must_use]
fn gnu_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 5381;
    for &b in name {
        h = h.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    h
}

fn vaddr_to_offset(
    vaddr: u64,
    pt_load_vaddr: u64,
    pt_load_offset: u64,
    image_len: usize,
) -> Option<usize> {
    let off = i128::from(vaddr)
        .checked_add(i128::from(pt_load_offset))?
        .checked_sub(i128::from(pt_load_vaddr))?;
    let off_usize = usize::try_from(off).ok()?;
    (off_usize < image_len).then_some(off_usize)
}

fn cstr_matches(image: &[u8], strtab_off: usize, name_off: usize, target: &[u8]) -> bool {
    let Some(start) = strtab_off.checked_add(name_off) else {
        return false;
    };
    let Some(tail) = image.get(start..) else {
        return false;
    };
    let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    tail.get(..nul) == Some(target)
}

fn find_vdso_version(
    image: &[u8],
    strtab_off: usize,
    verdef_off: usize,
    version: &str,
) -> Option<u16> {
    const VER_FLG_BASE: u16 = 0x1;
    let target_hash = elf_hash(version.as_bytes());
    let mut cur = verdef_off;
    for _ in 0..1024 {
        if cur.checked_add(20)? > image.len() {
            return None;
        }
        let vd_flags = read_u16_le(image, cur + 2)?;
        let vd_ndx = read_u16_le(image, cur + 4)?;
        let vd_hash = read_u32_le(image, cur + 8)?;
        let vd_aux = read_u32_le(image, cur + 12)? as usize;
        let vd_next = read_u32_le(image, cur + 16)? as usize;

        if (vd_flags & VER_FLG_BASE) == 0 {
            let aux_off = cur.checked_add(vd_aux)?;
            if aux_off.checked_add(8)? > image.len() {
                return None;
            }
            let vda_name = read_u32_le(image, aux_off)? as usize;
            if vd_hash == target_hash
                && cstr_matches(image, strtab_off, vda_name, version.as_bytes())
            {
                return Some(vd_ndx & 0x7fff);
            }
        }

        if vd_next == 0 {
            break;
        }
        cur = cur.checked_add(vd_next)?;
    }
    None
}

/// Parses an in-memory ELF64 shared object (such as Linux vDSO mapped at `AT_SYSINFO_EHDR`)
/// using `PT_LOAD` and `PT_DYNAMIC` (`DT_STRTAB`, `DT_SYMTAB`, `DT_HASH`, `DT_GNU_HASH`,
/// `DT_VERSYM`, `DT_VERDEF`), returning the image offset of `symbol_name`.
#[must_use]
pub fn parse_elf64_vdso_symbol(
    elf_bytes: &[u8],
    symbol_name: &str,
    version: Option<&str>,
) -> Option<usize> {
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const DT_NULL: u64 = 0;
    const DT_HASH: u64 = 4;
    const DT_STRTAB: u64 = 5;
    const DT_SYMTAB: u64 = 6;
    const DT_GNU_HASH: u64 = 0x6fff_fef5;
    const DT_VERSYM: u64 = 0x6fff_fff0;
    const DT_VERDEF: u64 = 0x6fff_fffc;
    const SHN_UNDEF: u16 = 0;
    const STT_NOTYPE: u8 = 0;
    const STT_FUNC: u8 = 2;
    const STB_GLOBAL: u8 = 1;
    const STB_WEAK: u8 = 2;

    if elf_bytes.len() < 64 {
        return None;
    }
    if &elf_bytes[0..4] != b"\x7fELF" || elf_bytes[4] != 2 || elf_bytes[5] != 1 {
        return None;
    }
    let e_phoff = usize::try_from(read_u64_le(elf_bytes, 32)?).ok()?;
    let e_phentsize = usize::from(read_u16_le(elf_bytes, 54)?);
    let e_phnum = usize::from(read_u16_le(elf_bytes, 56)?);
    if e_phoff == 0 || e_phentsize < 56 || e_phnum == 0 || e_phnum > 128 {
        return None;
    }

    let mut pt_load: Option<(u64, u64, u64)> = None;
    let mut pt_dynamic: Option<(usize, usize)> = None;

    for idx in 0..e_phnum {
        let off = e_phoff.checked_add(idx.checked_mul(e_phentsize)?)?;
        if off.checked_add(56)? > elf_bytes.len() {
            return None;
        }
        let p_type = read_u32_le(elf_bytes, off)?;
        let p_offset = read_u64_le(elf_bytes, off + 8)?;
        let p_vaddr = read_u64_le(elf_bytes, off + 16)?;
        let p_filesz = read_u64_le(elf_bytes, off + 32)?;
        let p_memsz = read_u64_le(elf_bytes, off + 40)?;
        match p_type {
            PT_LOAD if pt_load.is_none() => {
                pt_load = Some((p_offset, p_vaddr, p_memsz));
            }
            PT_DYNAMIC if pt_dynamic.is_none() => {
                let dyn_off = usize::try_from(p_offset).ok()?;
                let dyn_sz = usize::try_from(p_filesz.max(p_memsz)).ok()?;
                if dyn_off.checked_add(dyn_sz)? > elf_bytes.len() {
                    return None;
                }
                pt_dynamic = Some((dyn_off, dyn_sz));
            }
            _ => {}
        }
    }

    let (load_offset, load_vaddr, load_memsz) = pt_load?;
    let (dyn_off, dyn_sz) = pt_dynamic?;
    let dyn_end = dyn_off.checked_add(dyn_sz)?;
    if dyn_end > elf_bytes.len() {
        return None;
    }

    let mut strtab_vaddr: Option<u64> = None;
    let mut symtab_vaddr: Option<u64> = None;
    let mut hash_vaddr: Option<u64> = None;
    let mut gnu_hash_vaddr: Option<u64> = None;
    let mut versym_vaddr: Option<u64> = None;
    let mut verdef_vaddr: Option<u64> = None;

    let mut cur = dyn_off;
    while cur.checked_add(16)? <= dyn_end {
        let d_tag = read_u64_le(elf_bytes, cur)?;
        let d_val = read_u64_le(elf_bytes, cur + 8)?;
        if d_tag == DT_NULL {
            break;
        }
        match d_tag {
            DT_STRTAB => strtab_vaddr = Some(d_val),
            DT_SYMTAB => symtab_vaddr = Some(d_val),
            DT_HASH => hash_vaddr = Some(d_val),
            DT_GNU_HASH => gnu_hash_vaddr = Some(d_val),
            DT_VERSYM => versym_vaddr = Some(d_val),
            DT_VERDEF => verdef_vaddr = Some(d_val),
            _ => {}
        }
        cur += 16;
    }

    let strtab_off = vaddr_to_offset(strtab_vaddr?, load_vaddr, load_offset, elf_bytes.len())?;
    let symtab_off = vaddr_to_offset(symtab_vaddr?, load_vaddr, load_offset, elf_bytes.len())?;
    let hash_off =
        hash_vaddr.and_then(|v| vaddr_to_offset(v, load_vaddr, load_offset, elf_bytes.len()));
    let gnu_hash_off =
        gnu_hash_vaddr.and_then(|v| vaddr_to_offset(v, load_vaddr, load_offset, elf_bytes.len()));
    if hash_off.is_none() && gnu_hash_off.is_none() {
        return None;
    }

    let verdef_off =
        verdef_vaddr.and_then(|v| vaddr_to_offset(v, load_vaddr, load_offset, elf_bytes.len()));
    let versym_off = if verdef_off.is_some() {
        versym_vaddr.and_then(|v| vaddr_to_offset(v, load_vaddr, load_offset, elf_bytes.len()))
    } else {
        None
    };

    let expected_ver = match (version, verdef_off, versym_off) {
        (Some(ver_str), Some(vd_off), Some(_)) => {
            Some(find_vdso_version(elf_bytes, strtab_off, vd_off, ver_str)?)
        }
        _ => None,
    };

    let check_sym = |sym_idx: u32| -> Option<usize> {
        let sym_off = symtab_off.checked_add((sym_idx as usize).checked_mul(24)?)?;
        if sym_off.checked_add(24)? > elf_bytes.len() {
            return None;
        }
        let st_name = read_u32_le(elf_bytes, sym_off)? as usize;
        let st_info = elf_bytes[sym_off + 4];
        let st_type = st_info & 0x0f;
        let st_bind = st_info >> 4;
        let st_shndx = read_u16_le(elf_bytes, sym_off + 6)?;
        let st_value = read_u64_le(elf_bytes, sym_off + 8)?;

        if (st_type != STT_FUNC && st_type != STT_NOTYPE)
            || (st_bind != STB_GLOBAL && st_bind != STB_WEAK)
            || st_shndx == SHN_UNDEF
            || st_value == 0
        {
            return None;
        }
        if !cstr_matches(elf_bytes, strtab_off, st_name, symbol_name.as_bytes()) {
            return None;
        }
        if let (Some(vs_off), Some(req_ver)) = (versym_off, expected_ver) {
            let entry_off = vs_off.checked_add((sym_idx as usize).checked_mul(2)?)?;
            let sym_ver = read_u16_le(elf_bytes, entry_off)? & 0x7fff;
            if sym_ver != req_ver {
                return None;
            }
        }
        let resolved_off = vaddr_to_offset(st_value, load_vaddr, load_offset, elf_bytes.len())?;
        let load_off_usize = usize::try_from(load_offset).ok()?;
        let load_memsz_usize = usize::try_from(load_memsz).ok()?;
        let rel = resolved_off.checked_sub(load_off_usize)?;
        (rel < load_memsz_usize).then_some(resolved_off)
    };

    if let Some(gh_off) = gnu_hash_off {
        if gh_off.checked_add(16)? > elf_bytes.len() {
            return None;
        }
        let nbuckets = read_u32_le(elf_bytes, gh_off)? as usize;
        let symoffset = read_u32_le(elf_bytes, gh_off + 4)?;
        let bloom_size = read_u32_le(elf_bytes, gh_off + 8)? as usize;
        if nbuckets == 0 || bloom_size == 0 {
            return None;
        }
        let bloom_bytes = bloom_size.checked_mul(8)?;
        let buckets_off = gh_off.checked_add(16)?.checked_add(bloom_bytes)?;
        let chains_off = buckets_off.checked_add(nbuckets.checked_mul(4)?)?;
        if chains_off > elf_bytes.len() {
            return None;
        }

        let target_hash = gnu_hash(symbol_name.as_bytes());
        let bucket_idx = (target_hash as usize) % nbuckets;
        let mut sym_idx = read_u32_le(elf_bytes, buckets_off + bucket_idx * 4)?;
        if sym_idx < symoffset {
            return None;
        }
        let max_steps = (elf_bytes.len() - chains_off) / 4;
        for _ in 0..max_steps {
            let chain_slot = (sym_idx - symoffset) as usize;
            let chain_off = chains_off.checked_add(chain_slot.checked_mul(4)?)?;
            let hash_word = read_u32_le(elf_bytes, chain_off)?;
            if (hash_word | 1) == (target_hash | 1)
                && let Some(resolved) = check_sym(sym_idx)
            {
                return Some(resolved);
            }
            if (hash_word & 1) != 0 {
                break;
            }
            sym_idx = sym_idx.checked_add(1)?;
        }
        return None;
    }

    let h_off = hash_off?;
    if h_off.checked_add(8)? > elf_bytes.len() {
        return None;
    }
    let nbucket = read_u32_le(elf_bytes, h_off)? as usize;
    let nchain = read_u32_le(elf_bytes, h_off + 4)? as usize;
    if nbucket == 0 || nchain == 0 {
        return None;
    }
    let buckets_off = h_off.checked_add(8)?;
    let chains_off = buckets_off.checked_add(nbucket.checked_mul(4)?)?;
    if chains_off.checked_add(nchain.checked_mul(4)?)? > elf_bytes.len() {
        return None;
    }

    let target_hash = elf_hash(symbol_name.as_bytes());
    let bucket_idx = (target_hash as usize) % nbucket;
    let mut sym_idx = read_u32_le(elf_bytes, buckets_off + bucket_idx * 4)?;
    for _ in 0..nchain {
        if sym_idx == 0 || (sym_idx as usize) >= nchain {
            break;
        }
        if let Some(resolved) = check_sym(sym_idx) {
            return Some(resolved);
        }
        sym_idx = read_u32_le(elf_bytes, chains_off + (sym_idx as usize) * 4)?;
    }
    None
}

/// Resolves `__vdso_gettimeofday` from an in-memory ELF64 `PT_LOAD` + `PT_DYNAMIC` image.
#[must_use]
pub fn parse_elf64_vdso_gettimeofday(elf_bytes: &[u8]) -> Option<usize> {
    parse_elf64_vdso_symbol(elf_bytes, "__vdso_gettimeofday", None)
}

/// Resolves live vDSO entrypoints from an `AT_SYSINFO_EHDR` base address.
///
/// Returns `None` when `ehdr_addr == 0`, misaligned, not on Linux, or malformed.
#[must_use]
pub fn resolve_vdso_from_ehdr_addr(ehdr_addr: usize) -> Option<VdsoSyms> {
    if ehdr_addr < 4096 || (ehdr_addr & 0x7) != 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        linux::resolve_vdso_live(ehdr_addr)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = buf.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let slice: [u8; 8] = buf.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

/// Linux direct kernel syscall implementation without `libc`.
#[cfg(target_os = "linux")]
pub mod linux {
    use core::arch::asm;
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::net::{IpAddr, SocketAddr};
    use std::path::{Component, Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::Duration;

    use super::{
        EINTR, EINVAL, OsError, VdsoSyms, checked_timespec_nanos, fill_random_with,
        parse_elf64_vdso_symbol, read_u16_le, read_u32_le, read_u64_le, validate_linux_openat_args,
    };

    #[cfg(target_arch = "x86_64")]
    mod nr {
        pub const SYS_READ: usize = 0;
        pub const SYS_WRITE: usize = 1;
        pub const SYS_CLOSE: usize = 3;
        pub const SYS_POLL: usize = 7;
        pub const SYS_NANOSLEEP: usize = 35;
        pub const SYS_GETPID: usize = 39;
        pub const SYS_SOCKET: usize = 41;
        pub const SYS_CONNECT: usize = 42;
        pub const SYS_SENDTO: usize = 44;
        pub const SYS_RECVFROM: usize = 45;
        pub const SYS_SETSOCKOPT: usize = 54;
        pub const SYS_GETSOCKOPT: usize = 55;
        pub const SYS_CLONE: usize = 56;
        pub const SYS_DUP3: usize = 292;
        pub const SYS_EXECVE: usize = 59;
        pub const SYS_WAIT4: usize = 61;
        pub const SYS_FCNTL: usize = 72;
        pub const SYS_IOCTL: usize = 16;
        pub const SYS_GETCWD: usize = 79;
        pub const SYS_UNAME: usize = 63;
        pub const SYS_GETTIMEOFDAY: usize = 96;
        pub const SYS_GETDENTS64: usize = 217;
        pub const SYS_CLOCK_GETTIME: usize = 228;
        pub const SYS_EXIT_GROUP: usize = 231;
        pub const SYS_OPENAT: usize = 257;
        pub const SYS_MKDIRAT: usize = 258;
        pub const SYS_NEWFSTATAT: usize = 262;
        pub const SYS_UNLINKAT: usize = 263;
        pub const SYS_READLINKAT: usize = 267;
        pub const SYS_PIPE2: usize = 293;
        pub const SYS_GETRANDOM: usize = 318;
    }

    #[cfg(target_arch = "aarch64")]
    mod nr {
        pub const SYS_GETCWD: usize = 17;
        pub const SYS_FCNTL: usize = 25;
        pub const SYS_IOCTL: usize = 29;
        pub const SYS_MKDIRAT: usize = 34;
        pub const SYS_UNLINKAT: usize = 35;
        pub const SYS_OPENAT: usize = 56;
        pub const SYS_CLOSE: usize = 57;
        pub const SYS_PIPE2: usize = 59;
        pub const SYS_GETDENTS64: usize = 61;
        pub const SYS_READ: usize = 63;
        pub const SYS_WRITE: usize = 64;
        pub const SYS_PPOLL: usize = 73;
        pub const SYS_READLINKAT: usize = 78;
        pub const SYS_NEWFSTATAT: usize = 79;
        pub const SYS_EXIT_GROUP: usize = 94;
        pub const SYS_NANOSLEEP: usize = 101;
        pub const SYS_CLOCK_GETTIME: usize = 113;
        pub const SYS_UNAME: usize = 160;
        pub const SYS_GETTIMEOFDAY: usize = 169;
        pub const SYS_GETPID: usize = 172;
        pub const SYS_SOCKET: usize = 198;
        pub const SYS_CONNECT: usize = 203;
        pub const SYS_SENDTO: usize = 206;
        pub const SYS_RECVFROM: usize = 207;
        pub const SYS_SETSOCKOPT: usize = 208;
        pub const SYS_GETSOCKOPT: usize = 209;
        pub const SYS_CLONE: usize = 220;
        pub const SYS_DUP3: usize = 24;
        pub const SYS_EXECVE: usize = 221;
        pub const SYS_WAIT4: usize = 260;
        pub const SYS_GETRANDOM: usize = 278;
    }

    pub const AT_FDCWD: isize = -100;
    pub const AT_SYMLINK_NOFOLLOW: usize = 0x100;
    pub const AT_REMOVEDIR: usize = 0x200;

    pub const O_RDONLY: usize = 0x0;
    pub const O_WRONLY: usize = 0x1;
    pub const O_CREAT: usize = 0x40;
    pub const O_TRUNC: usize = 0x200;
    pub const O_NONBLOCK: usize = 0x800;
    pub const O_CLOEXEC: usize = 0x80000;
    #[cfg(target_arch = "x86_64")]
    pub const O_DIRECTORY: usize = 0x10000;
    #[cfg(target_arch = "aarch64")]
    pub const O_DIRECTORY: usize = 0x4000;

    pub const F_GETFD: usize = 1;
    pub const F_SETFD: usize = 2;
    pub const F_GETFL: usize = 3;
    pub const F_SETFL: usize = 4;
    pub const FD_CLOEXEC: usize = 1;

    pub const S_IFMT: u32 = 0xf000;
    pub const S_IFDIR: u32 = 0x4000;
    pub const S_IFREG: u32 = 0x8000;
    pub const S_IFLNK: u32 = 0xa000;

    pub const AF_INET: usize = 2;
    pub const AF_INET6: usize = 10;
    pub const SOCK_STREAM: usize = 1;
    pub const SOCK_DGRAM: usize = 2;
    pub const SOCK_NONBLOCK: usize = 0x800;
    pub const SOCK_CLOEXEC: usize = 0x80000;
    pub const SOL_SOCKET: usize = 1;
    pub const SO_ERROR: usize = 4;
    pub const SO_RCVTIMEO: usize = 20;
    pub const SO_SNDTIMEO: usize = 21;

    pub const POLLIN: i16 = 0x001;
    pub const POLLOUT: i16 = 0x004;

    pub const CLOCK_REALTIME: usize = 0;
    pub const CLOCK_MONOTONIC: usize = 1;

    pub const ENOENT: i32 = 2;
    pub const EEXIST: i32 = 17;
    pub const ELOOP: i32 = 40;
    pub const ETIMEDOUT: i32 = 110;
    pub const EINPROGRESS: i32 = 115;

    const MAX_SYMLINK_HOPS: usize = 40;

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

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct PollFd {
        pub fd: i32,
        pub events: i16,
        pub revents: i16,
    }

    #[cfg(target_arch = "x86_64")]
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Stat {
        pub st_dev: u64,
        pub st_ino: u64,
        pub st_nlink: u64,
        pub st_mode: u32,
        pub st_uid: u32,
        pub st_gid: u32,
        pub __pad0: i32,
        pub st_rdev: u64,
        pub st_size: i64,
        pub st_blksize: i64,
        pub st_blocks: i64,
        pub st_atime: i64,
        pub st_atime_nsec: i64,
        pub st_mtime: i64,
        pub st_mtime_nsec: i64,
        pub st_ctime: i64,
        pub st_ctime_nsec: i64,
        pub __unused: [i64; 3],
    }

    #[cfg(target_arch = "aarch64")]
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Stat {
        pub st_dev: u64,
        pub st_ino: u64,
        pub st_mode: u32,
        pub st_nlink: u32,
        pub st_uid: u32,
        pub st_gid: u32,
        pub st_rdev: u64,
        pub __pad1: u64,
        pub st_size: i64,
        pub st_blksize: i32,
        pub __pad2: i32,
        pub st_blocks: i64,
        pub st_atime: i64,
        pub st_atime_nsec: i64,
        pub st_mtime: i64,
        pub st_mtime_nsec: i64,
        pub st_ctime: i64,
        pub st_ctime_nsec: i64,
        pub __unused: [i32; 2],
    }

    impl Stat {
        #[must_use]
        pub const fn is_file(&self) -> bool {
            (self.st_mode & S_IFMT) == S_IFREG
        }

        #[must_use]
        pub const fn is_dir(&self) -> bool {
            (self.st_mode & S_IFMT) == S_IFDIR
        }

        #[must_use]
        pub const fn is_symlink(&self) -> bool {
            (self.st_mode & S_IFMT) == S_IFLNK
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockAddrIn6 {
        sin6_family: u16,
        sin6_port: u16,
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
        sin6_scope_id: u32,
    }

    /// RAII descriptor wrapper ensuring kernel fds are closed on all exit paths.
    pub struct OwnedFd(pub i32);

    impl Drop for OwnedFd {
        fn drop(&mut self) {
            let _ = close_fd(self.0);
        }
    }

    /// Invokes a 6-argument Linux syscall directly via `syscall` (`x86_64`).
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

    pub(crate) fn path_to_cbytes(path: &Path) -> Result<Vec<u8>, OsError> {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(OsError { errno: EINVAL });
        }
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.extend_from_slice(bytes);
        out.push(0);
        Ok(out)
    }

    /// Reads `AT_SYSINFO_EHDR` from `/proc/self/auxv` via direct syscalls.
    fn read_at_sysinfo_ehdr() -> Option<usize> {
        const AT_NULL: usize = 0;
        const AT_SYSINFO_EHDR: usize = 33;
        let fd = openat(AT_FDCWD, b"/proc/self/auxv\0", O_RDONLY | O_CLOEXEC, 0).ok()?;
        let _guard = OwnedFd(fd);
        let mut raw = Vec::new();
        let mut chunk = [0u8; 512];
        while let Ok(n) = read_fd(fd, &mut chunk) {
            if n == 0 || raw.len() >= 16_384 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        let word_sz = core::mem::size_of::<usize>();
        let pair_sz = word_sz * 2;
        for pair in raw.chunks_exact(pair_sz) {
            let a_type = usize::from_ne_bytes(pair[..word_sz].try_into().ok()?);
            let a_val = usize::from_ne_bytes(pair[word_sz..].try_into().ok()?);
            if a_type == AT_NULL {
                break;
            }
            if a_type == AT_SYSINFO_EHDR {
                return (a_val != 0).then_some(a_val);
            }
        }
        None
    }

    /// Resolves live vDSO entrypoints from an `AT_SYSINFO_EHDR` address.
    pub(crate) fn resolve_vdso_live(ehdr_addr: usize) -> Option<VdsoSyms> {
        let hdr = unsafe { core::slice::from_raw_parts(ehdr_addr as *const u8, 64) };
        if &hdr[0..4] != b"\x7fELF" || hdr[4] != 2 || hdr[5] != 1 {
            return None;
        }
        let e_type = read_u16_le(hdr, 16)?;
        if e_type != 3 {
            return None;
        }
        let e_phoff = usize::try_from(read_u64_le(hdr, 32)?).ok()?;
        let e_phentsize = usize::from(read_u16_le(hdr, 54)?);
        let e_phnum = usize::from(read_u16_le(hdr, 56)?);
        if e_phoff < 64 || e_phentsize < 56 || e_phnum == 0 || e_phnum > 64 {
            return None;
        }
        let phdr_end = e_phoff.checked_add(e_phnum.checked_mul(e_phentsize)?)?;
        if phdr_end > 65_536 {
            return None;
        }
        let phdr_bytes = unsafe { core::slice::from_raw_parts(ehdr_addr as *const u8, phdr_end) };
        let mut mapped_len = phdr_end;
        for idx in 0..e_phnum {
            let off = e_phoff + idx * e_phentsize;
            let p_type = read_u32_le(phdr_bytes, off)?;
            if p_type == 1 {
                let p_offset = usize::try_from(read_u64_le(phdr_bytes, off + 8)?).ok()?;
                let p_memsz = usize::try_from(read_u64_le(phdr_bytes, off + 40)?).ok()?;
                if let Some(end) = p_offset.checked_add(p_memsz)
                    && end <= 16 * 1024 * 1024
                {
                    mapped_len = mapped_len.max(end);
                }
            }
        }
        let img = unsafe { core::slice::from_raw_parts(ehdr_addr as *const u8, mapped_len) };

        #[cfg(target_arch = "x86_64")]
        let (clk_off, tod_off) = (
            parse_elf64_vdso_symbol(img, "__vdso_clock_gettime", Some("LINUX_2.6")),
            parse_elf64_vdso_symbol(img, "__vdso_gettimeofday", Some("LINUX_2.6")),
        );
        #[cfg(target_arch = "aarch64")]
        let (clk_off, tod_off) = (
            parse_elf64_vdso_symbol(img, "__kernel_clock_gettime", Some("LINUX_2.6.39"))
                .or_else(|| parse_elf64_vdso_symbol(img, "__vdso_clock_gettime", None)),
            parse_elf64_vdso_symbol(img, "__kernel_gettimeofday", Some("LINUX_2.6.39"))
                .or_else(|| parse_elf64_vdso_symbol(img, "__vdso_gettimeofday", None)),
        );

        let clock_gettime = clk_off.and_then(|o| ehdr_addr.checked_add(o)).unwrap_or(0);
        let gettimeofday = tod_off.and_then(|o| ehdr_addr.checked_add(o)).unwrap_or(0);
        if clock_gettime == 0 && gettimeofday == 0 {
            None
        } else {
            Some(VdsoSyms {
                clock_gettime,
                gettimeofday,
            })
        }
    }

    fn vdso_syms() -> Option<VdsoSyms> {
        static VDSO_CACHE: OnceLock<Option<VdsoSyms>> = OnceLock::new();
        *VDSO_CACHE.get_or_init(|| {
            let ehdr = read_at_sysinfo_ehdr()?;
            resolve_vdso_live(ehdr)
        })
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

    /// Writes all bytes in `buf` to `fd` via direct `SYS_WRITE`.
    pub fn write_all_fd(fd: i32, buf: &[u8]) -> Result<(), OsError> {
        let mut off = 0usize;
        while off < buf.len() {
            let n = write_fd(fd, &buf[off..])?;
            if n == 0 {
                return Err(OsError { errno: super::EIO });
            }
            off += n;
        }
        Ok(())
    }

    /// Reads exact `buf.len()` bytes from `fd` via direct `SYS_READ`.
    pub fn read_exact_fd(fd: i32, buf: &mut [u8]) -> Result<(), OsError> {
        let mut off = 0usize;
        while off < buf.len() {
            let n = read_fd(fd, &mut buf[off..])?;
            if n == 0 {
                return Err(OsError { errno: super::EIO });
            }
            off += n;
        }
        Ok(())
    }

    /// Closes `fd` via direct `SYS_CLOSE`.
    pub fn close_fd(fd: i32) -> Result<(), OsError> {
        unsafe { syscall6(nr::SYS_CLOSE, fd as usize, 0, 0, 0, 0, 0) }?;
        Ok(())
    }

    /// Opens a NUL-terminated path relative to `dirfd` via direct `SYS_OPENAT`.
    pub fn openat(dirfd: isize, c_path: &[u8], flags: usize, mode: usize) -> Result<i32, OsError> {
        validate_linux_openat_args(c_path)?;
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

    /// Invokes `SYS_FCNTL` directly on `fd`.
    pub fn fcntl(fd: i32, cmd: usize, arg: usize) -> Result<usize, OsError> {
        unsafe { syscall6(nr::SYS_FCNTL, fd as usize, cmd, arg, 0, 0, 0) }
    }

    /// Invokes `SYS_NEWFSTATAT` directly.
    pub fn newfstatat(dirfd: isize, c_path: &[u8], flags: usize) -> Result<Stat, OsError> {
        validate_linux_openat_args(c_path)?;
        let mut st = Stat::default();
        unsafe {
            syscall6(
                nr::SYS_NEWFSTATAT,
                dirfd as usize,
                c_path.as_ptr() as usize,
                (&raw mut st) as usize,
                flags,
                0,
                0,
            )
        }?;
        Ok(st)
    }

    /// Invokes `SYS_MKDIRAT` directly.
    pub fn mkdirat(dirfd: isize, c_path: &[u8], mode: usize) -> Result<(), OsError> {
        validate_linux_openat_args(c_path)?;
        unsafe {
            syscall6(
                nr::SYS_MKDIRAT,
                dirfd as usize,
                c_path.as_ptr() as usize,
                mode,
                0,
                0,
                0,
            )
        }?;
        Ok(())
    }

    /// Invokes `SYS_UNLINKAT` directly.
    pub fn unlinkat(dirfd: isize, c_path: &[u8], flags: usize) -> Result<(), OsError> {
        validate_linux_openat_args(c_path)?;
        unsafe {
            syscall6(
                nr::SYS_UNLINKAT,
                dirfd as usize,
                c_path.as_ptr() as usize,
                flags,
                0,
                0,
                0,
            )
        }?;
        Ok(())
    }

    /// Invokes `SYS_READLINKAT` directly.
    pub fn readlinkat(dirfd: isize, c_path: &[u8], buf: &mut [u8]) -> Result<usize, OsError> {
        validate_linux_openat_args(c_path)?;
        unsafe {
            syscall6(
                nr::SYS_READLINKAT,
                dirfd as usize,
                c_path.as_ptr() as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                0,
                0,
            )
        }
    }

    /// Invokes `SYS_GETDENTS64` directly.
    pub fn getdents64(fd: i32, buf: &mut [u8]) -> Result<usize, OsError> {
        unsafe {
            syscall6(
                nr::SYS_GETDENTS64,
                fd as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                0,
                0,
                0,
            )
        }
    }

    /// Invokes `SYS_GETCWD` directly and returns the current working directory.
    pub fn getcwd() -> Result<PathBuf, OsError> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            syscall6(
                nr::SYS_GETCWD,
                buf.as_mut_ptr() as usize,
                buf.len(),
                0,
                0,
                0,
                0,
            )
        }?;
        let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
        Ok(PathBuf::from(OsString::from_vec(buf[..end].to_vec())))
    }

    /// Invokes `SYS_EXECVE` directly.
    ///
    /// # Safety
    /// Pointers in `argv` and `envp` must be valid NUL-terminated arrays ending with a null pointer.
    pub unsafe fn execve(
        path: *const u8,
        argv: *const *const u8,
        envp: *const *const u8,
    ) -> Result<usize, OsError> {
        unsafe {
            syscall6(
                nr::SYS_EXECVE,
                path as usize,
                argv as usize,
                envp as usize,
                0,
                0,
                0,
            )
        }
    }

    /// Invokes `SYS_WAIT4` directly, retrying on `EINTR`.
    pub fn wait4(pid: i32, status: &mut i32, options: i32) -> Result<i32, OsError> {
        let ret = retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_WAIT4,
                pid as isize as usize,
                (&raw mut *status) as usize,
                options as isize as usize,
                0,
                0,
                0,
            )
        })?;
        Ok(ret as i32)
    }

    /// Invokes `SYS_SOCKET` directly.
    pub fn socket(domain: usize, ty: usize, protocol: usize) -> Result<i32, OsError> {
        let fd = unsafe { syscall6(nr::SYS_SOCKET, domain, ty, protocol, 0, 0, 0) }?;
        Ok(fd as i32)
    }

    /// Invokes `SYS_CONNECT` directly.
    pub fn connect(fd: i32, addr: *const u8, addrlen: usize) -> Result<(), OsError> {
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_CONNECT,
                fd as usize,
                addr as usize,
                addrlen,
                0,
                0,
                0,
            )
        })?;
        Ok(())
    }

    /// Invokes `SYS_SENDTO` directly.
    pub fn sendto(
        fd: i32,
        buf: &[u8],
        flags: usize,
        dest_addr: usize,
        addrlen: usize,
    ) -> Result<usize, OsError> {
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_SENDTO,
                fd as usize,
                buf.as_ptr() as usize,
                buf.len(),
                flags,
                dest_addr,
                addrlen,
            )
        })
    }

    /// Invokes `SYS_RECVFROM` directly.
    pub fn recvfrom(
        fd: i32,
        buf: &mut [u8],
        flags: usize,
        src_addr: usize,
        addrlen_ptr: usize,
    ) -> Result<usize, OsError> {
        retry_eintr(|| unsafe {
            syscall6(
                nr::SYS_RECVFROM,
                fd as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                flags,
                src_addr,
                addrlen_ptr,
            )
        })
    }

    /// Invokes `SYS_SETSOCKOPT` directly.
    pub fn setsockopt(
        fd: i32,
        level: usize,
        optname: usize,
        optval: *const u8,
        optlen: usize,
    ) -> Result<(), OsError> {
        unsafe {
            syscall6(
                nr::SYS_SETSOCKOPT,
                fd as usize,
                level,
                optname,
                optval as usize,
                optlen,
                0,
            )
        }?;
        Ok(())
    }

    /// Invokes `SYS_GETSOCKOPT` directly.
    pub fn getsockopt(
        fd: i32,
        level: usize,
        optname: usize,
        optval: *mut u8,
        optlen: *mut u32,
    ) -> Result<(), OsError> {
        unsafe {
            syscall6(
                nr::SYS_GETSOCKOPT,
                fd as usize,
                level,
                optname,
                optval as usize,
                optlen as usize,
                0,
            )
        }?;
        Ok(())
    }

    /// Invokes `SYS_POLL` (`x86_64`) or `SYS_PPOLL` (`aarch64`) directly.
    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> Result<usize, OsError> {
        #[cfg(target_arch = "x86_64")]
        {
            retry_eintr(|| unsafe {
                syscall6(
                    nr::SYS_POLL,
                    fds.as_mut_ptr() as usize,
                    fds.len(),
                    timeout_ms as isize as usize,
                    0,
                    0,
                    0,
                )
            })
        }
        #[cfg(target_arch = "aarch64")]
        {
            let ts = if timeout_ms < 0 {
                None
            } else {
                let ms = timeout_ms as u64;
                Some(Timespec {
                    tv_sec: (ms / 1000) as i64,
                    tv_nsec: ((ms % 1000) * 1_000_000) as i64,
                })
            };
            let ts_ptr = ts.as_ref().map_or(0usize, |t| (&raw const *t) as usize);
            retry_eintr(|| unsafe {
                syscall6(
                    nr::SYS_PPOLL,
                    fds.as_mut_ptr() as usize,
                    fds.len(),
                    ts_ptr,
                    0,
                    0,
                    0,
                )
            })
        }
    }

    /// Reads `CLOCK_MONOTONIC` nanoseconds via in-memory vDSO with `SYS_CLOCK_GETTIME` fallback.
    pub fn clock_gettime_monotonic() -> Result<u64, OsError> {
        let mut ts = Timespec::default();
        if let Some(syms) = vdso_syms()
            && syms.clock_gettime != 0
        {
            let vdso_fn: unsafe extern "C" fn(usize, *mut Timespec) -> isize =
                unsafe { core::mem::transmute(syms.clock_gettime) };
            if unsafe { vdso_fn(CLOCK_MONOTONIC, &raw mut ts) } == 0 {
                return checked_timespec_nanos(ts.tv_sec, ts.tv_nsec);
            }
        }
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
        checked_timespec_nanos(ts.tv_sec, ts.tv_nsec)
    }

    /// Reads `CLOCK_REALTIME` seconds via in-memory vDSO with `SYS_CLOCK_GETTIME` / `SYS_GETTIMEOFDAY` fallback.
    pub fn wall_time_secs() -> Result<i64, OsError> {
        let mut ts = Timespec::default();
        if let Some(syms) = vdso_syms() {
            if syms.clock_gettime != 0 {
                let vdso_fn: unsafe extern "C" fn(usize, *mut Timespec) -> isize =
                    unsafe { core::mem::transmute(syms.clock_gettime) };
                if unsafe { vdso_fn(CLOCK_REALTIME, &raw mut ts) } == 0 {
                    return Ok(ts.tv_sec);
                }
            }
            if syms.gettimeofday != 0 {
                let mut tv = Timeval::default();
                let vdso_tod: unsafe extern "C" fn(*mut Timeval, usize) -> isize =
                    unsafe { core::mem::transmute(syms.gettimeofday) };
                if unsafe { vdso_tod(&raw mut tv, 0) } == 0 {
                    return Ok(tv.tv_sec);
                }
            }
        }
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
        fill_random_with(buf, |chunk| {
            retry_eintr(|| unsafe {
                syscall6(
                    nr::SYS_GETRANDOM,
                    chunk.as_mut_ptr() as usize,
                    chunk.len(),
                    0,
                    0,
                    0,
                    0,
                )
            })
        })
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

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct KernelTermios {
        pub c_iflag: u32,
        pub c_oflag: u32,
        pub c_cflag: u32,
        pub c_lflag: u32,
        pub c_line: u8,
        pub c_cc: [u8; 48],
    }

    impl Default for KernelTermios {
        fn default() -> Self {
            Self {
                c_iflag: 0,
                c_oflag: 0,
                c_cflag: 0,
                c_lflag: 0,
                c_line: 0,
                c_cc: [0; 48],
            }
        }
    }

    const TCGETS: usize = 0x5401;
    const TCSETS: usize = 0x5402;
    const ICANON: u32 = 0x0002;
    const ECHO: u32 = 0x0008;
    const VTIME: usize = 5;
    const VMIN: usize = 6;

    pub fn enable_raw_termios(fd: i32) -> Result<KernelTermios, OsError> {
        let mut orig = KernelTermios::default();
        unsafe {
            syscall6(
                nr::SYS_IOCTL,
                fd as usize,
                TCGETS,
                (&raw mut orig) as usize,
                0,
                0,
                0,
            )
        }?;
        let mut raw = orig;
        raw.c_lflag &= !(ICANON | ECHO);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        unsafe {
            syscall6(
                nr::SYS_IOCTL,
                fd as usize,
                TCSETS,
                (&raw const raw) as usize,
                0,
                0,
                0,
            )
        }?;
        Ok(orig)
    }

    pub fn restore_termios(fd: i32, orig: &KernelTermios) {
        let _ = unsafe {
            syscall6(
                nr::SYS_IOCTL,
                fd as usize,
                TCSETS,
                (orig as *const KernelTermios) as usize,
                0,
                0,
                0,
            )
        };
    }

    // =========================================================================
    // High-level libc-free FS, Env, Process, and Socket helpers for Linux
    // =========================================================================

    pub fn lstat_path(path: &Path) -> Result<Stat, OsError> {
        let c = path_to_cbytes(path)?;
        newfstatat(AT_FDCWD, &c, AT_SYMLINK_NOFOLLOW)
    }

    pub fn stat_path(path: &Path) -> Result<Stat, OsError> {
        let c = path_to_cbytes(path)?;
        newfstatat(AT_FDCWD, &c, 0)
    }

    pub fn read_link_path(path: &Path) -> Result<PathBuf, OsError> {
        use std::os::unix::ffi::OsStringExt;
        let c = path_to_cbytes(path)?;
        let mut buf = vec![0u8; 4096];
        let n = readlinkat(AT_FDCWD, &c, &mut buf)?;
        Ok(PathBuf::from(OsString::from_vec(buf[..n].to_vec())))
    }

    pub fn path_exists(path: &Path) -> bool {
        stat_path(path).is_ok()
    }

    pub fn is_file(path: &Path) -> bool {
        stat_path(path).is_ok_and(|st| st.is_file())
    }

    pub fn canonicalize(path: &Path) -> Result<PathBuf, OsError> {
        let mut pending: VecDeque<OsString> = VecDeque::new();
        let mut cur = if path.is_absolute() {
            PathBuf::from("/")
        } else {
            getcwd()?
        };
        for comp in path.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => pending.push_back(OsString::from("..")),
                Component::Normal(s) => pending.push_back(s.to_os_string()),
                Component::Prefix(_) => return Err(OsError { errno: EINVAL }),
            }
        }

        let mut hops = 0usize;
        while let Some(seg) = pending.pop_front() {
            if seg == "." {
                continue;
            }
            if seg == ".." {
                cur.pop();
                continue;
            }
            cur.push(&seg);
            let st = lstat_path(&cur)?;
            if st.is_symlink() {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(OsError { errno: ELOOP });
                }
                let target = read_link_path(&cur)?;
                let mut target_segs = VecDeque::new();
                if target.is_absolute() {
                    cur = PathBuf::from("/");
                } else {
                    cur.pop();
                }
                for comp in target.components() {
                    match comp {
                        Component::RootDir | Component::CurDir => {}
                        Component::ParentDir => target_segs.push_back(OsString::from("..")),
                        Component::Normal(s) => target_segs.push_back(s.to_os_string()),
                        Component::Prefix(_) => return Err(OsError { errno: EINVAL }),
                    }
                }
                while let Some(front) = target_segs.pop_back() {
                    pending.push_front(front);
                }
            }
        }
        let _ = stat_path(&cur)?;
        Ok(cur)
    }

    pub fn read_file(path: &Path) -> Result<Vec<u8>, OsError> {
        let c = path_to_cbytes(path)?;
        let fd = openat(AT_FDCWD, &c, O_RDONLY | O_CLOEXEC, 0)?;
        let _guard = OwnedFd(fd);
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = read_fd(fd, &mut buf)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }

    pub fn read_to_string(path: &Path) -> Result<String, String> {
        let bytes = read_file(path).map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }

    pub fn write_file(path: &Path, data: &[u8]) -> Result<(), OsError> {
        let c = path_to_cbytes(path)?;
        let fd = openat(
            AT_FDCWD,
            &c,
            O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,
            0o644,
        )?;
        let _guard = OwnedFd(fd);
        write_all_fd(fd, data)
    }

    pub fn create_dir_all(path: &Path) -> Result<(), OsError> {
        if path.as_os_str().is_empty() {
            return Ok(());
        }
        if stat_path(path).is_ok_and(|s| s.is_dir()) {
            return Ok(());
        }
        let mut acc = if path.is_absolute() {
            PathBuf::from("/")
        } else {
            PathBuf::new()
        };
        for comp in path.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    acc.push("..");
                }
                Component::Normal(seg) => {
                    acc.push(seg);
                    let c = path_to_cbytes(&acc)?;
                    match mkdirat(AT_FDCWD, &c, 0o755) {
                        Ok(()) => {}
                        Err(e) if e.errno == EEXIST => {
                            if !stat_path(&acc).is_ok_and(|s| s.is_dir()) {
                                return Err(e);
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                Component::Prefix(_) => return Err(OsError { errno: EINVAL }),
            }
        }
        Ok(())
    }

    pub fn remove_file(path: &Path) -> Result<(), OsError> {
        let c = path_to_cbytes(path)?;
        unlinkat(AT_FDCWD, &c, 0)
    }

    pub fn read_dir_names(path: &Path) -> Result<Vec<String>, OsError> {
        let c = path_to_cbytes(path)?;
        let fd = openat(AT_FDCWD, &c, O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0)?;
        let _guard = OwnedFd(fd);
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = getdents64(fd, &mut buf)?;
            if n == 0 {
                break;
            }
            let mut pos = 0usize;
            while pos + 19 <= n {
                let d_reclen = u16::from_le_bytes([buf[pos + 16], buf[pos + 17]]) as usize;
                if d_reclen < 19 || pos + d_reclen > n {
                    break;
                }
                let name_slice = &buf[pos + 19..pos + d_reclen];
                let nul = name_slice
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(name_slice.len());
                let name_bytes = &name_slice[..nul];
                if name_bytes != b"." && name_bytes != b".." {
                    out.push(String::from_utf8_lossy(name_bytes).into_owned());
                }
                pos += d_reclen;
            }
        }
        Ok(out)
    }

    pub fn remove_dir_all(path: &Path) -> Result<(), OsError> {
        let st = lstat_path(path)?;
        if !st.is_dir() {
            return remove_file(path);
        }
        for name in read_dir_names(path)? {
            let child = path.join(&name);
            let child_st = lstat_path(&child)?;
            if child_st.is_dir() {
                remove_dir_all(&child)?;
            } else {
                remove_file(&child)?;
            }
        }
        let c = path_to_cbytes(path)?;
        unlinkat(AT_FDCWD, &c, AT_REMOVEDIR)
    }

    pub fn lookup_env(key: &str) -> Option<String> {
        let data = read_file(Path::new("/proc/self/environ")).ok()?;
        let prefix = format!("{key}=");
        for item in data.split(|&b| b == 0) {
            if let Ok(s) = core::str::from_utf8(item)
                && let Some(val) = s.strip_prefix(&prefix)
            {
                return Some(val.to_owned());
            }
        }
        None
    }

    pub fn get_args() -> Vec<String> {
        let Ok(data) = read_file(Path::new("/proc/self/cmdline")) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in data.split(|&b| b == 0) {
            if !item.is_empty() {
                out.push(String::from_utf8_lossy(item).into_owned());
            }
        }
        out
    }

    fn resolve_exec_path(cmd: &str) -> Result<Vec<u8>, OsError> {
        if cmd.is_empty() {
            return Err(OsError { errno: ENOENT });
        }
        if cmd.contains('/') {
            let mut c = cmd.as_bytes().to_vec();
            c.push(0);
            let _ = stat_path(Path::new(cmd))?;
            return Ok(c);
        }
        let path_env = lookup_env("PATH").unwrap_or_else(|| "/bin:/usr/bin".to_owned());
        for dir in path_env.split(':') {
            let cand = if dir.is_empty() {
                PathBuf::from(cmd)
            } else {
                Path::new(dir).join(cmd)
            };
            if let Ok(st) = stat_path(&cand)
                && st.is_file()
                && (st.st_mode & 0o111) != 0
            {
                return path_to_cbytes(&cand);
            }
        }
        Err(OsError { errno: ENOENT })
    }

    /// Spawns and waits for `cmd` with `args` using direct `clone(SIGCHLD)` + `execve` + `wait4`.
    pub fn run_process(cmd: &str, args: &[String]) -> Result<i32, OsError> {
        run_process_with_stdout(cmd, args, false)
    }

    pub(crate) fn run_process_with_stdout(
        cmd: &str,
        args: &[String],
        quiet_stdout: bool,
    ) -> Result<i32, OsError> {
        let prog_cstr = resolve_exec_path(cmd)?;
        let mut arg_cstrs = Vec::with_capacity(args.len() + 1);
        let mut cmd_c = cmd.as_bytes().to_vec();
        cmd_c.push(0);
        arg_cstrs.push(cmd_c);
        for a in args {
            let mut v = a.as_bytes().to_vec();
            if v.contains(&0) {
                return Err(OsError { errno: EINVAL });
            }
            v.push(0);
            arg_cstrs.push(v);
        }
        let mut argv_ptrs: Vec<*const u8> = arg_cstrs.iter().map(|s| s.as_ptr()).collect();
        argv_ptrs.push(core::ptr::null());

        let env_raw = read_file(Path::new("/proc/self/environ")).unwrap_or_default();
        let env_cstrs: Vec<Vec<u8>> = env_raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let mut v = s.to_vec();
                v.push(0);
                v
            })
            .collect();
        let mut envp_ptrs: Vec<*const u8> = env_cstrs.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(core::ptr::null());

        const SIGCHLD: usize = 17;
        // Allocate nothing in child after clone!
        let pid = unsafe { syscall6(nr::SYS_CLONE, SIGCHLD, 0, 0, 0, 0, 0) }?;
        if pid == 0 {
            if !quiet_stdout || discard_process_stdout().is_ok() {
                let _ =
                    unsafe { execve(prog_cstr.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr()) };
            }
            let _ = unsafe { syscall6(nr::SYS_EXIT_GROUP, 127, 0, 0, 0, 0, 0) };
            unreachable!();
        }
        drop(env_cstrs);

        let mut status: i32 = 0;
        wait4(pid as i32, &mut status, 0)?;
        if (status & 0x7f) == 0 {
            Ok((status >> 8) & 0xff)
        } else {
            Ok(-1)
        }
    }

    fn discard_process_stdout() -> Result<(), OsError> {
        const STDOUT: i32 = 1;
        let sink = openat(AT_FDCWD, b"/dev/null\0", O_WRONLY, 0)?;
        if sink != STDOUT {
            let redirected =
                unsafe { syscall6(nr::SYS_DUP3, sink as usize, STDOUT as usize, 0, 0, 0, 0) };
            let _ = close_fd(sink);
            redirected?;
        }
        Ok(())
    }

    fn set_sock_timeout(fd: i32, opt: usize, timeout: Duration) -> Result<(), OsError> {
        let tv = Timeval {
            tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            tv_usec: i64::from(timeout.subsec_micros()),
        };
        setsockopt(
            fd,
            SOL_SOCKET,
            opt,
            (&raw const tv).cast::<u8>(),
            core::mem::size_of::<Timeval>(),
        )
    }

    fn connect_sockaddr(fd: i32, addr: SocketAddr) -> Result<(), OsError> {
        match addr {
            SocketAddr::V4(v4) => {
                let sa = SockAddrIn {
                    sin_family: AF_INET as u16,
                    sin_port: v4.port().to_be(),
                    sin_addr: v4.ip().octets(),
                    sin_zero: [0; 8],
                };
                connect(
                    fd,
                    (&raw const sa).cast::<u8>(),
                    core::mem::size_of::<SockAddrIn>(),
                )
            }
            SocketAddr::V6(v6) => {
                let sa = SockAddrIn6 {
                    sin6_family: AF_INET6 as u16,
                    sin6_port: v6.port().to_be(),
                    sin6_flowinfo: v6.flowinfo(),
                    sin6_addr: v6.ip().octets(),
                    sin6_scope_id: v6.scope_id(),
                };
                connect(
                    fd,
                    (&raw const sa).cast::<u8>(),
                    core::mem::size_of::<SockAddrIn6>(),
                )
            }
        }
    }

    /// Sends a UDP packet and receives up to `resp_buf.len()` bytes via direct Linux syscalls.
    pub fn udp_exchange(
        ns: SocketAddr,
        timeout: Duration,
        packet: &[u8],
        resp_buf: &mut [u8],
    ) -> Result<usize, OsError> {
        udp_exchange_validated(ns, timeout, packet, resp_buf, |_| true)
    }

    /// Sends a UDP packet and loops receiving responses until `accept` returns `true`
    /// or `timeout` elapses, discarding mismatched/spoofed datagrams.
    pub fn udp_exchange_validated<F>(
        ns: SocketAddr,
        timeout: Duration,
        packet: &[u8],
        resp_buf: &mut [u8],
        mut accept: F,
    ) -> Result<usize, OsError>
    where
        F: FnMut(&[u8]) -> bool,
    {
        let domain = match ns.ip() {
            IpAddr::V4(_) => AF_INET,
            IpAddr::V6(_) => AF_INET6,
        };
        let fd = socket(domain, SOCK_DGRAM | SOCK_CLOEXEC, 0)?;
        let _guard = OwnedFd(fd);
        set_sock_timeout(fd, SO_SNDTIMEO, timeout)?;
        connect_sockaddr(fd, ns)?;
        let sent = sendto(fd, packet, 0, 0, 0)?;
        if sent != packet.len() {
            return Err(OsError { errno: super::EIO });
        }

        let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        let start_ns = clock_gettime_monotonic()?;
        let deadline_ns = start_ns.saturating_add(timeout_ns);
        loop {
            let now_ns = clock_gettime_monotonic()?;
            if now_ns >= deadline_ns {
                return Err(OsError { errno: ETIMEDOUT });
            }
            let rem_ns = deadline_ns - now_ns;
            let rem_ms = i32::try_from(rem_ns.div_ceil(1_000_000))
                .unwrap_or(i32::MAX)
                .max(1);
            let mut pfd = [PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            }];
            let ready = poll(&mut pfd, rem_ms)?;
            if ready == 0 {
                return Err(OsError { errno: ETIMEDOUT });
            }
            set_sock_timeout(fd, SO_RCVTIMEO, Duration::from_nanos(rem_ns))?;
            match recvfrom(fd, resp_buf, 0, 0, 0) {
                Ok(n) => {
                    if accept(&resp_buf[..n]) {
                        return Ok(n);
                    }
                }
                Err(e) if e.errno == super::EAGAIN => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Reads the local hostname via `SYS_UNAME` (`nodename`), falling back to `/proc/sys/kernel/hostname`.
    pub fn hostname() -> Option<String> {
        let mut uts = [0u8; 390];
        if unsafe { syscall6(nr::SYS_UNAME, uts.as_mut_ptr() as usize, 0, 0, 0, 0, 0) }.is_ok() {
            let nodename = &uts[65..130];
            let nul = nodename
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(nodename.len());
            if let Ok(s) = core::str::from_utf8(&nodename[..nul]) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        read_to_string(Path::new("/proc/sys/kernel/hostname"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn connect_tcp_fd(addr: SocketAddr, timeout: Duration) -> Result<OwnedFd, OsError> {
        let domain = match addr.ip() {
            IpAddr::V4(_) => AF_INET,
            IpAddr::V6(_) => AF_INET6,
        };
        let fd = socket(domain, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0)?;
        let guard = OwnedFd(fd);

        match connect_sockaddr(fd, addr) {
            Ok(()) => {}
            Err(e) if e.errno == EINPROGRESS => {
                let timeout_ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
                let mut pfd = [PollFd {
                    fd,
                    events: POLLOUT,
                    revents: 0,
                }];
                let ready = poll(&mut pfd, timeout_ms)?;
                if ready == 0 {
                    return Err(OsError { errno: ETIMEDOUT });
                }
                let mut so_err: i32 = 0;
                let mut so_len = core::mem::size_of::<i32>() as u32;
                getsockopt(
                    fd,
                    SOL_SOCKET,
                    SO_ERROR,
                    (&raw mut so_err).cast::<u8>(),
                    &raw mut so_len,
                )?;
                if so_err != 0 {
                    return Err(OsError { errno: so_err });
                }
            }
            Err(e) => return Err(e),
        }

        let flags = fcntl(fd, F_GETFL, 0)?;
        fcntl(fd, F_SETFL, flags & !O_NONBLOCK)?;
        set_sock_timeout(fd, SO_RCVTIMEO, timeout)?;
        set_sock_timeout(fd, SO_SNDTIMEO, timeout)?;
        Ok(guard)
    }

    /// Blocking TCP stream backed directly by Linux socket syscalls (`ADR 0010`).
    pub struct LinuxTcpStream {
        fd: OwnedFd,
    }

    impl LinuxTcpStream {
        /// Connects a TCP socket to `addr` with `timeout` via direct Linux syscalls.
        pub fn connect_timeout(addr: SocketAddr, timeout: Duration) -> Result<Self, OsError> {
            let fd = connect_tcp_fd(addr, timeout)?;
            Ok(Self { fd })
        }
    }

    impl std::io::Read for LinuxTcpStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            read_fd(self.fd.0, buf).map_err(|e| std::io::Error::from_raw_os_error(e.errno))
        }
    }

    impl std::io::Write for LinuxTcpStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            write_fd(self.fd.0, buf).map_err(|e| std::io::Error::from_raw_os_error(e.errno))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Connects a TCP socket with `timeout`, sends a 2-byte length-prefixed DNS query,
    /// and reads the length-prefixed DNS response via direct Linux syscalls.
    pub fn tcp_dns_exchange(
        ns: SocketAddr,
        timeout: Duration,
        packet: &[u8],
    ) -> Result<Vec<u8>, OsError> {
        let guard = connect_tcp_fd(ns, timeout)?;
        let fd = guard.0;

        let len_prefix = (packet.len() as u16).to_be_bytes();
        write_all_fd(fd, &len_prefix)?;
        write_all_fd(fd, packet)?;

        let mut resp_len_buf = [0u8; 2];
        read_exact_fd(fd, &mut resp_len_buf)?;
        let resp_len = usize::from(u16::from_be_bytes(resp_len_buf));
        let mut resp_buf = vec![0u8; resp_len];
        read_exact_fd(fd, &mut resp_buf)?;
        Ok(resp_buf)
    }
}

/// Thin Darwin `/usr/lib/libSystem.B.dylib` ABI boundary (ADR 0007, ADR 0010).
#[cfg(target_os = "macos")]
pub mod darwin {
    use super::{EINTR, OsError, checked_timespec_nanos};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: i64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct PollFd {
        pub fd: i32,
        pub events: i16,
        pub revents: i16,
    }

    pub const F_GETFL: i32 = 3;
    pub const F_SETFL: i32 = 4;
    pub const F_SETFD: i32 = 2;
    pub const FD_CLOEXEC: i32 = 1;
    pub const O_NONBLOCK: i32 = 0x0004;
    pub const POLLIN: i16 = 0x0001;
    pub const CLOCK_REALTIME: i32 = 0;
    pub const CLOCK_MONOTONIC: i32 = 6;
    const TCSANOW: i32 = 0;
    const ICANON: u64 = 0x0100;
    const ECHO: u64 = 0x0008;
    const VMIN: usize = 16;
    const VTIME: usize = 17;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DarwinTermios {
        pub c_iflag: u64,
        pub c_oflag: u64,
        pub c_cflag: u64,
        pub c_lflag: u64,
        pub c_cc: [u8; 20],
        pub c_ispeed: u64,
        pub c_ospeed: u64,
    }

    #[link(name = "System")]
    unsafe extern "C" {
        fn getpid() -> i32;
        fn pipe(fds: *mut i32) -> i32;
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        fn arc4random_buf(buf: *mut u8, nbytes: usize);
        fn nanosleep(rqtp: *const Timespec, rmtp: *mut Timespec) -> i32;
        fn gethostname(name: *mut u8, namelen: usize) -> i32;
        fn tcgetattr(fd: i32, termios_p: *mut DarwinTermios) -> i32;
        fn tcsetattr(fd: i32, optional_actions: i32, termios_p: *const DarwinTermios) -> i32;
        fn __error() -> *mut i32;
    }

    pub fn enable_raw_termios(fd: i32) -> Result<DarwinTermios, OsError> {
        let mut orig = DarwinTermios::default();
        if unsafe { tcgetattr(fd, &raw mut orig) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        let mut raw = orig;
        raw.c_lflag &= !(ICANON | ECHO);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        if unsafe { tcsetattr(fd, TCSANOW, &raw const raw) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        Ok(orig)
    }

    pub fn restore_termios(fd: i32, orig: &DarwinTermios) {
        let _ = unsafe { tcsetattr(fd, TCSANOW, orig) };
    }

    #[inline]
    fn last_errno() -> i32 {
        unsafe { *__error() }
    }

    pub fn current_pid() -> u32 {
        unsafe { getpid() as u32 }
    }

    /// Creates a Go `sigNoteSetup`-compatible pipe: both fds `FD_CLOEXEC`, only `write_fd` `O_NONBLOCK`.
    pub fn pipe_signote_cloexec() -> Result<(i32, i32), OsError> {
        let mut fds = [0i32; 2];
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return Err(OsError {
                errno: last_errno(),
            });
        }
        for fd in fds {
            let _ = unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
        }
        let wflags = unsafe { fcntl(fds[1], F_GETFL, 0) };
        if wflags >= 0 {
            let _ = unsafe { fcntl(fds[1], F_SETFL, wflags | O_NONBLOCK) };
        }
        Ok((fds[0], fds[1]))
    }

    pub fn fd_has_nonblock(fd: i32) -> bool {
        let flags = unsafe { fcntl(fd, F_GETFL, 0) };
        flags >= 0 && (flags & O_NONBLOCK) != 0
    }

    pub fn poll_readable(fd: i32) -> Result<bool, OsError> {
        let mut pfd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        loop {
            let rc = unsafe { poll(&raw mut pfd, 1, 0) };
            if rc < 0 {
                let e = last_errno();
                if e == EINTR {
                    continue;
                }
                return Err(OsError { errno: e });
            }
            return Ok(rc > 0 && (pfd.revents & POLLIN) != 0);
        }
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
        checked_timespec_nanos(ts.tv_sec, ts.tv_nsec)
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

    pub fn hostname() -> Option<String> {
        let mut buf = [0u8; 256];
        if unsafe { gethostname(buf.as_mut_ptr(), buf.len()) } != 0 {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        core::str::from_utf8(&buf[..nul])
            .ok()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

#[cfg(any(target_os = "wasi", target_os = "windows"))]
mod std_fallback {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use super::{EINVAL, EOVERFLOW, OsError};

    static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

    pub fn wall_time_secs() -> Result<i64, OsError> {
        let dur = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| OsError { errno: EINVAL })?;
        i64::try_from(dur.as_secs()).map_err(|_| OsError { errno: EOVERFLOW })
    }

    pub fn monotonic_nanos() -> Result<u64, OsError> {
        let origin = MONOTONIC_EPOCH.get_or_init(Instant::now);
        u64::try_from(origin.elapsed().as_nanos()).map_err(|_| OsError { errno: EOVERFLOW })
    }

    pub fn sleep_ms(ms: u64) -> Result<(), OsError> {
        std::thread::sleep(Duration::from_millis(ms));
        Ok(())
    }
}

#[cfg(target_os = "wasi")]
mod wasi {
    use super::OsError;

    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    unsafe extern "C" {
        fn random_get(buf: *mut u8, buf_len: usize) -> u16;
    }

    pub fn random_bytes(buf: &mut [u8]) -> Result<(), OsError> {
        if buf.is_empty() {
            return Ok(());
        }
        // SAFETY: `buf.as_mut_ptr()` points to `buf.len()` writable bytes for the call duration.
        let code = unsafe { random_get(buf.as_mut_ptr(), buf.len()) };
        if code == 0 {
            Ok(())
        } else {
            Err(OsError {
                errno: i32::from(code),
            })
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use core::ffi::c_void;

    use super::{EIO, OsError};

    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    pub fn random_bytes(buf: &mut [u8]) -> Result<(), OsError> {
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: `chunk` is valid writable memory of length `chunk.len() <= u32::MAX`.
            let status = unsafe {
                BCryptGenRandom(
                    core::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status < 0 {
                return Err(OsError { errno: EIO });
            }
        }
        Ok(())
    }

    pub fn hostname() -> Option<String> {
        std::env::var("COMPUTERNAME")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
}

/// Async-signal-safe pipe notification primitive modeled after Go's `sigNote` (`os_darwin.go`).
///
/// Only the write end is `O_NONBLOCK`; the read end remains blocking for `wait` (`sigNoteSleep`).
pub struct SigNote {
    #[cfg_attr(any(target_os = "wasi", target_os = "windows"), allow(dead_code))]
    read_fd: i32,
    #[cfg_attr(any(target_os = "wasi", target_os = "windows"), allow(dead_code))]
    write_fd: i32,
}

impl SigNote {
    /// Allocates a close-on-exec pipe pair (`O_NONBLOCK` on `write_fd` only).
    pub fn new() -> Result<Self, OsError> {
        #[cfg(target_os = "linux")]
        {
            let (rfd, wfd) = linux::pipe2(linux::O_CLOEXEC)?;
            let fl = linux::fcntl(wfd, linux::F_GETFL, 0)?;
            linux::fcntl(wfd, linux::F_SETFL, fl | linux::O_NONBLOCK)?;
            Ok(Self {
                read_fd: rfd,
                write_fd: wfd,
            })
        }
        #[cfg(target_os = "macos")]
        {
            let (rfd, wfd) = darwin::pipe_signote_cloexec()?;
            Ok(Self {
                read_fd: rfd,
                write_fd: wfd,
            })
        }
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            Err(OsError { errno: ENOSYS })
        }
    }

    /// Returns whether the read end has `O_NONBLOCK` enabled (expected `false`).
    #[must_use]
    pub fn read_is_nonblocking(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            linux::fcntl(self.read_fd, linux::F_GETFL, 0)
                .is_ok_and(|f| (f & linux::O_NONBLOCK) != 0)
        }
        #[cfg(target_os = "macos")]
        {
            darwin::fd_has_nonblock(self.read_fd)
        }
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            false
        }
    }

    /// Returns whether the write end has `O_NONBLOCK` enabled (expected `true`).
    #[must_use]
    pub fn write_is_nonblocking(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            linux::fcntl(self.write_fd, linux::F_GETFL, 0)
                .is_ok_and(|f| (f & linux::O_NONBLOCK) != 0)
        }
        #[cfg(target_os = "macos")]
        {
            darwin::fd_has_nonblock(self.write_fd)
        }
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            false
        }
    }

    /// Sends a wakeup byte without allocating or locking (`EINTR`/`EAGAIN` safe).
    pub fn wake(&self) -> Result<(), OsError> {
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            Err(OsError { errno: ENOSYS })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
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
    }

    /// Blocks until a wakeup byte is received (modeled after Go's `sigNoteSleep`).
    pub fn wait(&self) -> Result<(), OsError> {
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            Err(OsError { errno: ENOSYS })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut byte = [0u8; 1];
            #[cfg(target_os = "linux")]
            let n = linux::read_fd(self.read_fd, &mut byte)?;
            #[cfg(target_os = "macos")]
            let n = darwin::read_fd(self.read_fd, &mut byte)?;
            if n == 0 {
                return Err(OsError { errno: EIO });
            }
            Ok(())
        }
    }

    /// Non-blocking poll + drain of pending notification bytes; returns `true` if signaled.
    pub fn try_wait(&self) -> Result<bool, OsError> {
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            Err(OsError { errno: ENOSYS })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut buf = [0u8; 64];
            let mut signaled = false;
            loop {
                #[cfg(target_os = "linux")]
                let readable = {
                    let mut pfd = [linux::PollFd {
                        fd: self.read_fd,
                        events: linux::POLLIN,
                        revents: 0,
                    }];
                    linux::poll(&mut pfd, 0)? > 0 && (pfd[0].revents & linux::POLLIN) != 0
                };
                #[cfg(target_os = "macos")]
                let readable = darwin::poll_readable(self.read_fd)?;

                if !readable {
                    return Ok(signaled);
                }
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
    #[cfg(target_os = "windows")]
    {
        Ok(std::process::id())
    }
    #[cfg(target_os = "wasi")]
    {
        Err(OsError { errno: ENOSYS })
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
    #[cfg(any(target_os = "wasi", target_os = "windows"))]
    {
        std_fallback::monotonic_nanos()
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
    #[cfg(any(target_os = "wasi", target_os = "windows"))]
    {
        std_fallback::wall_time_secs()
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
    #[cfg(target_os = "wasi")]
    {
        wasi::random_bytes(buf)
    }
    #[cfg(target_os = "windows")]
    {
        windows::random_bytes(buf)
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
    #[cfg(any(target_os = "wasi", target_os = "windows"))]
    {
        std_fallback::sleep_ms(ms)
    }
}

/// Returns the system hostname, if available.
#[must_use]
pub fn hostname() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        linux::hostname()
    }
    #[cfg(target_os = "macos")]
    {
        darwin::hostname()
    }
    #[cfg(target_os = "windows")]
    {
        windows::hostname()
    }
    #[cfg(target_os = "wasi")]
    {
        None
    }
}

/// RAII guard switching a TTY file descriptor to raw non-canonical mode and restoring on drop.
pub struct RawTermiosGuard {
    #[cfg_attr(any(target_os = "wasi", target_os = "windows"), allow(dead_code))]
    fd: i32,
    #[cfg(target_os = "linux")]
    orig: linux::KernelTermios,
    #[cfg(target_os = "macos")]
    orig: darwin::DarwinTermios,
}

impl RawTermiosGuard {
    /// Enables raw input mode (`!ICANON & !ECHO`) on `fd` (typically `0` for stdin).
    pub fn enter(fd: i32) -> Result<Self, OsError> {
        #[cfg(target_os = "linux")]
        {
            let orig = linux::enable_raw_termios(fd)?;
            Ok(Self { fd, orig })
        }
        #[cfg(target_os = "macos")]
        {
            let orig = darwin::enable_raw_termios(fd)?;
            Ok(Self { fd, orig })
        }
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            let _ = fd;
            Err(OsError { errno: ENOSYS })
        }
    }
}

impl Drop for RawTermiosGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        linux::restore_termios(self.fd, &self.orig);
        #[cfg(target_os = "macos")]
        darwin::restore_termios(self.fd, &self.orig);
    }
}
