//! Descriptor I/O whose sandbox policy depends on the opened vnode.

use std::ffi::c_void;

use crate::sandbox::{operation, permit_fd};

/// `ssize_t read(int, void *, size_t)`.
pub unsafe extern "C" fn read(fd: i32, buffer: *mut c_void, length: usize) -> isize {
    if !permit_fd(operation::FILE_READ_DATA, fd) {
        return -1;
    }
    unsafe { libc::read(fd, buffer, length) }
}

/// `ssize_t pread(int, void *, size_t, off_t)`.
pub unsafe extern "C" fn pread(fd: i32, buffer: *mut c_void, length: usize, offset: i64) -> isize {
    if !permit_fd(operation::FILE_READ_DATA, fd) {
        return -1;
    }
    unsafe { libc::pread(fd, buffer, length, offset) }
}

/// `ssize_t readv(int, const struct iovec *, int)`.
pub unsafe extern "C" fn readv(fd: i32, iov: *const libc::iovec, count: i32) -> isize {
    if count < 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    if !permit_fd(operation::FILE_READ_DATA, fd) {
        return -1;
    }
    unsafe { libc::readv(fd, iov, count) }
}

/// `ssize_t pwrite(int, const void *, size_t, off_t)`.
pub unsafe extern "C" fn pwrite(
    fd: i32,
    buffer: *const c_void,
    length: usize,
    offset: i64,
) -> isize {
    if !permit_fd(operation::FILE_WRITE_DATA, fd) {
        return -1;
    }
    unsafe { libc::pwrite(fd, buffer, length, offset) }
}

/// `int fsync(int)`.
pub unsafe extern "C" fn fsync(fd: i32) -> i32 {
    if !permit_fd(operation::FILE_WRITE_DATA, fd) {
        return -1;
    }
    unsafe { libc::fsync(fd) }
}

/// `int ftruncate(int, off_t)`.
pub unsafe extern "C" fn ftruncate(fd: i32, length: i64) -> i32 {
    if !permit_fd(operation::FILE_WRITE_DATA, fd) {
        return -1;
    }
    unsafe { libc::ftruncate(fd, length) }
}

exports::exports! {
    functions {
        "read" => read,
        "pread" => pread,
        "readv" => readv,
        "pwrite" => pwrite,
        "fsync" => fsync,
        "ftruncate" => ftruncate,
    }
}
