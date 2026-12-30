//! Where the worker is installed: beside the file this code is loaded from, a host's plugin or the program itself, or
//! beside the running program.

use std::path::{Path, PathBuf};

use crate::library::{PACKED_WORKER, WORKER};

/// The worker's program, where one is installed.
pub(crate) fn worker() -> Option<PathBuf> {
    places().into_iter().find(|program| program.is_file())
}

/// Where [`worker`] looks, in its order. The worker beside the library comes first: it was built with it.
pub(crate) fn places() -> Vec<PathBuf> {
    let names = [WORKER, PACKED_WORKER];
    let own = own_file();
    let own = own
        .iter()
        .flat_map(|file| names.map(|name| near(file, name)));
    let running = names.map(cibucan_kit::places_beside);
    let mut places: Vec<PathBuf> = Vec::new();
    for place in own.chain(running).flatten() {
        if !places.contains(&place) {
            places.push(place);
        }
    }
    places
}

/// `name` in the folder `file` is in, and in the one above.
fn near(file: &Path, name: &str) -> Vec<PathBuf> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let folders = file.ancestors().skip(1).take(2);
    folders.map(|folder| folder.join(&name)).collect()
}

/// The file this code was loaded from; `None` where the system does not say it in full, as Linux does of a program
/// started by a relative path.
fn own_file() -> Option<PathBuf> {
    said_file().filter(|file| file.is_absolute())
}

#[cfg(unix)]
fn said_file() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut about = core::mem::MaybeUninit::<libc::Dl_info>::uninit();
    // SAFETY: the address is this function's own, and `about` is read only where the call says it wrote it.
    let about = unsafe {
        if libc::dladdr(said_file as *const libc::c_void, about.as_mut_ptr()) == 0 {
            return None;
        }
        about.assume_init()
    };
    if about.dli_fname.is_null() {
        return None;
    }
    // SAFETY: a string of the loader's that ends in NUL and lives as long as this code is loaded.
    let name = unsafe { core::ffi::CStr::from_ptr(about.dli_fname) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes())))
}

#[cfg(windows)]
fn said_file() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    /// The longest path Windows has, in UTF-16 units.
    const LONGEST: usize = 32_768;
    let mut module = core::ptr::null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: with this flag the name is any address in the module: this function's own.
    if unsafe { GetModuleHandleExW(flags, said_file as *const u16, &raw mut module) } == 0 {
        return None;
    }
    let mut name = vec![0_u16; LONGEST];
    // SAFETY: the module is loaded, as this code runs in it, and the buffer has the length given.
    let length = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), LONGEST as u32) };
    let length = usize::try_from(length).ok()?;
    (length > 0 && length < LONGEST)
        .then(|| PathBuf::from(std::ffi::OsString::from_wide(&name[..length])))
}

#[cfg(not(any(unix, windows)))]
fn said_file() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::{near, own_file, places};
    use crate::library::WORKER;

    #[test]
    fn this_code_knows_the_file_it_was_loaded_from() {
        let own = own_file().expect("the system says it");
        let running = std::env::current_exe().expect("this test is a program");
        let whole = |path: &std::path::Path| path.canonicalize().expect("it is there");
        assert_eq!(whole(&own), whole(&running));
    }

    #[test]
    fn a_worker_is_looked_for_beside_the_library_and_in_the_folder_above() {
        let folder = std::env::temp_dir().join("host").join("plugins");
        let file = format!("{WORKER}{}", std::env::consts::EXE_SUFFIX);
        let above = folder.parent().expect("a folder above");
        assert_eq!(
            near(&folder.join("engine.so"), WORKER),
            [folder.join(&file), above.join(&file)]
        );
    }

    #[test]
    fn no_place_is_looked_at_twice() {
        let mut places = places();
        let all = places.len();
        places.sort();
        places.dedup();
        assert_eq!(places.len(), all);
        assert!(all >= 4, "both names, in two folders: {places:?}");
    }
}
