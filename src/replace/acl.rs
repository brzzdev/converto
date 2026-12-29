use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

/// `ACL_TYPE_EXTENDED` in `<sys/acl.h>`, the only type macOS supports.
const EXTENDED: c_uint = 0x100;

unsafe extern "C" {
    fn acl_free(acl: *mut c_void) -> c_int;
    fn acl_get_file(path: *const c_char, kind: c_uint) -> *mut c_void;
    fn acl_init(count: c_int) -> *mut c_void;
    fn acl_set_file(path: *const c_char, kind: c_uint, acl: *mut c_void) -> c_int;
}

/// Removes a file's ACL, including what it inherited from its folder.
pub fn clear(file: &Path) -> io::Result<()> {
    // SAFETY: `acl_init` has no preconditions.
    match Acl::new(unsafe { acl_init(0) })?.write(file) {
        Err(error) if error.kind() == ErrorKind::Unsupported => Ok(()),
        other => other,
    }
}

/// Copies an ACL as it is. `copyfile` would leave out what the original inherited.
pub fn copy(original: &Path, result: &Path) -> io::Result<()> {
    match Acl::read(original) {
        Err(error) if [ErrorKind::NotFound, ErrorKind::Unsupported].contains(&error.kind()) => {
            Ok(())
        }
        other => other?.write(result),
    }
}

struct Acl(NonNull<c_void>);

impl Acl {
    fn new(acl: *mut c_void) -> io::Result<Self> {
        NonNull::new(acl)
            .map(Self)
            .ok_or_else(io::Error::last_os_error)
    }

    /// Fails with `NotFound` if the file has no ACL.
    fn read(file: &Path) -> io::Result<Self> {
        let path = CString::new(file.as_os_str().as_bytes())?;
        // SAFETY: `path` is a C string that outlives the call.
        Self::new(unsafe { acl_get_file(path.as_ptr(), EXTENDED) })
    }

    fn write(&self, file: &Path) -> io::Result<()> {
        let path = CString::new(file.as_os_str().as_bytes())?;
        // SAFETY: `path` is a C string and `self.0` an ACL, and both outlive the call.
        match unsafe { acl_set_file(path.as_ptr(), EXTENDED, self.0.as_ptr()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Acl {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `acl_init` or `acl_get_file`, and is freed only here.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}
