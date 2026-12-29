use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

/// `ACL_TYPE_EXTENDED` in `<sys/acl.h>`, the only type macOS supports.
const EXTENDED: c_uint = 0x100;

unsafe extern "C" {
    fn acl_free(acl: *mut c_void) -> c_int;
    fn acl_get_fd_np(file: c_int, kind: c_uint) -> *mut c_void;
    fn acl_init(count: c_int) -> *mut c_void;
    fn acl_set_file(path: *const c_char, kind: c_uint, acl: *mut c_void) -> c_int;
}

pub struct Acl(NonNull<c_void>);

impl Acl {
    /// Removes a file's ACL, including what it inherited from its folder.
    pub fn clear(file: &Path) -> io::Result<()> {
        // SAFETY: `acl_init` has no preconditions.
        let empty = NonNull::new(unsafe { acl_init(0) }).ok_or_else(io::Error::last_os_error)?;
        match Self(empty).write(file) {
            Err(error) if error.kind() == ErrorKind::Unsupported => Ok(()),
            other => other,
        }
    }

    /// Reads a file's ACL, including what it inherited, which `copyfile` would leave out.
    pub fn read(file: &File) -> io::Result<Option<Self>> {
        // SAFETY: the descriptor stays open for the call.
        if let Some(acl) = NonNull::new(unsafe { acl_get_fd_np(file.as_raw_fd(), EXTENDED) }) {
            return Ok(Some(Self(acl)));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            ErrorKind::NotFound | ErrorKind::Unsupported => Ok(None),
            _ => Err(error),
        }
    }

    pub fn write(&self, file: &Path) -> io::Result<()> {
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
        // SAFETY: `self.0` came from `acl_init` or `acl_get_fd_np`, and is freed only here.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}
