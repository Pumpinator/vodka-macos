//! Optional ARM64EC operations for the translated x64 executable. Only the
//! CrossArch launcher opts in. Keep all memory ownership on the calling side.
use std::ffi::c_void;

pub struct Kernels {
    pub alloc: unsafe extern "C" fn() -> *mut c_void,
    pub free: unsafe extern "C" fn(*mut c_void),
    pub zlib:
        unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize, *mut usize) -> i32,
    decode: unsafe extern "C" fn(*const u8, *mut u32, usize, usize, usize) -> u32,
    strips: unsafe extern "C" fn(
        *const u8,
        *mut u8,
        usize,
        usize,
        usize,
        usize,
        *const u16,
        *const u32,
        u32,
    ),
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "gnu"))]
static NATIVE: std::sync::OnceLock<Kernels> = std::sync::OnceLock::new();

#[inline]
pub fn kernels() -> Option<&'static Kernels> {
    #[cfg(all(windows, target_arch = "x86_64", target_env = "gnu"))]
    return NATIVE.get();
    #[cfg(not(all(windows, target_arch = "x86_64", target_env = "gnu")))]
    None
}

/// Called once, before starting workers. A requested experiment must never
/// silently report x64 timings for a missing DLL or a mismatched ABI.
#[cfg(all(windows, target_arch = "x86_64", target_env = "gnu"))]
pub fn enable() -> std::io::Result<()> {
    use std::io::Error;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let dll = std::env::current_exe()?.with_file_name("vodka_arm64ec.dll");
    let path: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: absolute NUL-terminated path next to this private executable.
    // Retain the module for process lifetime, including TLS destructors.
    let module = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(Error::last_os_error());
    }
    macro_rules! export {
        ($symbol:literal) => {{
            // SAFETY: versioned exports in tools/macos/arm64ec/kernels.c
            // match the C ABI signatures in Kernels. Resolve all or none.
            unsafe {
                let addr = GetProcAddress(module, $symbol.as_ptr().cast())
                    .ok_or_else(Error::last_os_error)?;
                std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(addr)
            }
        }};
    }
    NATIVE
        .set(Kernels {
            alloc: export!(c"vodka_alloc_v1"),
            free: export!(c"vodka_free_v1"),
            zlib: export!(c"vodka_zlib_v1"),
            decode: export!(c"vodka_decode_v1"),
            strips: export!(c"vodka_strips_v1"),
        })
        .map_err(|_| Error::other("ARM64EC already initialized"))
}

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "gnu")))]
pub fn enable() -> std::io::Result<()> {
    Err(std::io::Error::other(
        "ARM64EC kernels require the macOS x64 cross build",
    ))
}

impl Kernels {
    /// On success initialize exactly one entry per word and return the highest index.
    pub fn decode(
        &self,
        words: &[[u8; 4]],
        [a, b, c]: [usize; 3],
        out: &mut [std::mem::MaybeUninit<u32>],
    ) -> Option<u32> {
        let n = a.checked_add(b)?.checked_add(c)?;
        if n == 0 || n != words.len() || n != out.len() {
            return None;
        }
        // SAFETY: disjoint slices of n words. The C side uses memcpy for
        // unaligned input and writes all n entries, including invalid ones.
        Some(unsafe { (self.decode)(words.as_ptr().cast(), out.as_mut_ptr().cast(), a, b, c) })
    }

    /// Copy one band of whole macro-tiles. Return false without writing for
    /// any unsupported geometry. Check the axis offsets once per band, never
    /// once per texel. Each axis contributes disjoint bits to the tile offset.
    #[allow(clippy::too_many_arguments)]
    pub fn band(
        &self,
        detile: bool,
        src: &[u8],
        dst: &mut [u8],
        pitch: usize,
        tiles: usize,
        width: usize,
        height: usize,
        rows: usize,
        bytes: usize,
        x: &[u16],
        y: &[u32],
    ) -> bool {
        let mode = match (rows, bytes) {
            (4, 16) => 0,
            (2, 16) => 1,
            (2, 32) => 2,
            _ => return false,
        };
        let Some(block) = width.checked_mul(height) else {
            return false;
        };
        let Some(total) = block.checked_mul(tiles) else {
            return false;
        };
        if total < 65536
            || !block.is_power_of_two()
            || !height.is_multiple_of(rows)
            || x.len().checked_mul(bytes) != Some(width)
            || y.len() < height
        {
            return false;
        }
        let row = total / height;
        let Some(needed) = (height - 1)
            .checked_mul(pitch)
            .and_then(|v| v.checked_add(row))
        else {
            return false;
        };
        let (tiled, linear) = if detile {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        let strip = rows * bytes;
        if pitch < row
            || tiled < total
            || linear < needed
            || x.iter().any(|&c| usize::from(c) >= block / strip)
            || y[..height]
                .iter()
                .step_by(rows)
                .any(|&off| off as usize >= block || !(off as usize).is_multiple_of(strip))
        {
            return false;
        }
        // SAFETY: aligned strip offsets below a power-of-two block remain
        // aligned and in range when ORed. The final linear row fits, and
        // neither the input nor the output can alias the other.
        unsafe {
            (self.strips)(
                src.as_ptr(),
                dst.as_mut_ptr(),
                pitch,
                tiles,
                x.len(),
                height,
                x.as_ptr(),
                y.as_ptr(),
                mode + if detile { 0 } else { 3 },
            );
        }
        true
    }
}
