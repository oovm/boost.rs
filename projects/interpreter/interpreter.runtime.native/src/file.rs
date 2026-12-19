//! Native file stream ABI. Providers translate these results into language values.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    ptr, slice, str,
};

/// Owned file resource; native callers can only store or transfer its pointer.
pub struct FileHandle(File);

/// File operation status. Output locations are unchanged on failure.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Ok = 0,
    EndOfStream = 1,
    InvalidArgument = 2,
    OsError = 3,
}

/// Opens a UTF-8 path: 0 = read, 1 = truncate or create, 2 = append or create,
/// 3 = read/write or create without truncation. The caller owns the result on success.
///
/// # Safety
/// The path range must be initialized and readable for the call. The output
/// must be writable, aligned and disjoint from the path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_open(path: *const u8, len: usize, mode: u32, out: *mut *mut FileHandle) -> FileStatus {
    if path.is_null() || len == 0 || len > isize::MAX as usize || out.is_null() {
        return FileStatus::InvalidArgument;
    }
    let bytes = unsafe { slice::from_raw_parts(path, len) };
    let Ok(path) = str::from_utf8(bytes)
    else {
        return FileStatus::InvalidArgument;
    };
    if bytes.contains(&0) {
        return FileStatus::InvalidArgument;
    }
    let mut options = OpenOptions::new();
    match mode {
        0 => options.read(true),
        1 => options.write(true).create(true).truncate(true),
        2 => options.append(true).create(true),
        3 => options.read(true).write(true).create(true).truncate(false),
        _ => return FileStatus::InvalidArgument,
    };
    match options.open(path) {
        Ok(file) => {
            unsafe { ptr::write(out, Box::into_raw(Box::new(FileHandle(file)))) };
            FileStatus::Ok
        }
        Err(_) => FileStatus::OsError,
    }
}

/// Reads up to the given capacity. A zero capacity is rejected; a zero-byte
/// read with positive capacity is EOF and writes zero to the output count.
///
/// # Safety
/// The handle must be open and exclusively accessible for the call. The buffer
/// must be initialized, writable and exclusively borrowed until return. The
/// output count must be writable, aligned and disjoint from the buffer and handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_read(handle: *mut FileHandle, buffer: *mut u8, capacity: usize, written: *mut usize) -> FileStatus {
    if buffer.is_null() || capacity == 0 || capacity > isize::MAX as usize || written.is_null() {
        return FileStatus::InvalidArgument;
    }
    let Some(handle) = (unsafe { handle.as_mut() })
    else {
        return FileStatus::InvalidArgument;
    };
    let buffer = unsafe { slice::from_raw_parts_mut(buffer, capacity) };
    loop {
        match handle.0.read(buffer) {
            Ok(count) => {
                unsafe { ptr::write(written, count) };
                return if count == 0 { FileStatus::EndOfStream } else { FileStatus::Ok };
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return FileStatus::OsError,
        }
    }
}

/// Consumes the handle on either outcome. Idempotence belongs to its owner.
///
/// # Safety
/// A non-null handle must be owned, live, and unused by any other caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_close(handle: *mut FileHandle) -> FileStatus {
    if handle.is_null() {
        return FileStatus::InvalidArgument;
    }
    let FileHandle(file) = *unsafe { Box::from_raw(handle) };
    close_file(file)
}

#[cfg(target_os = "windows")]
fn close_file(file: File) -> FileStatus {
    use std::{ffi::c_void, os::windows::io::IntoRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    // Take ownership out of File so its destructor cannot close the handle twice.
    if unsafe { CloseHandle(file.into_raw_handle()) } != 0 { FileStatus::Ok } else { FileStatus::OsError }
}

#[cfg(target_os = "linux")]
fn close_file(file: File) -> FileStatus {
    use std::{ffi::c_int, os::fd::IntoRawFd};
    unsafe extern "C" {
        fn close(fd: c_int) -> c_int;
    }
    // On Linux, retrying close after an error can close a reused descriptor.
    if unsafe { close(file.into_raw_fd()) } == 0 { FileStatus::Ok } else { FileStatus::OsError }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_actual_bytes_until_eof_and_preserves_error_boundaries() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let expected = std::fs::read(path).unwrap();
        assert!(!expected.is_empty());
        let mut file = ptr::null_mut();
        let mut buffer = [0; 13];
        let mut written = usize::MAX;
        let mut actual = Vec::new();
        // All borrows stay within each call; close consumes the only handle.
        unsafe {
            assert_eq!(nyar_fs_v0_open(path.as_ptr(), path.len(), 0, &mut file), FileStatus::Ok);
            assert_eq!(nyar_fs_v0_read(file, buffer.as_mut_ptr(), 0, &mut written), FileStatus::InvalidArgument);
            assert_eq!(written, usize::MAX);
            loop {
                let status = nyar_fs_v0_read(file, buffer.as_mut_ptr(), buffer.len(), &mut written);
                if status == FileStatus::EndOfStream {
                    assert_eq!(written, 0);
                    break;
                }
                assert_eq!(status, FileStatus::Ok);
                actual.extend_from_slice(&buffer[..written]);
                assert!(actual.len() <= expected.len());
            }
            assert_eq!(nyar_fs_v0_close(file), FileStatus::Ok);
            let mut rejected = ptr::null_mut();
            let impossible = format!("{path}/not-a-directory");
            assert_eq!(nyar_fs_v0_open(impossible.as_ptr(), impossible.len(), 0, &mut rejected), FileStatus::OsError);
            assert_eq!(nyar_fs_v0_open(path.as_ptr(), path.len(), 4, &mut rejected), FileStatus::InvalidArgument);
            assert!(rejected.is_null());
        }
        assert_eq!(actual, expected);
    }
}
