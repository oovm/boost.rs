//! Native file stream ABI. Providers translate these results into language values.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    ptr, slice, str,
};

/// Owned file resource; native callers can only store or transfer its pointer.
pub struct FileHandle(File);

/// File operation status. Each operation defines when its outputs are written.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Ok = 0,
    EndOfStream = 1,
    InvalidArgument = 2,
    OsError = 3,
    BufferTooSmall = 4,
    InvalidEncoding = 5,
}

// All path operations accept the same counted UTF-8 representation. Even on
// Unix, reject NUL before handing a path to the OS.
unsafe fn read_path<'a>(path: *const u8, len: usize) -> Result<&'a str, FileStatus> {
    if path.is_null() || len == 0 || len > isize::MAX as usize {
        return Err(FileStatus::InvalidArgument);
    }
    let bytes = unsafe { slice::from_raw_parts(path, len) };
    let path = str::from_utf8(bytes).map_err(|_| FileStatus::InvalidArgument)?;
    if bytes.contains(&0) { Err(FileStatus::InvalidArgument) } else { Ok(path) }
}

/// Opens a UTF-8 path: 0 = read, 1 = truncate or create, 2 = append or create,
/// 3 = read/write or create without truncation. The caller owns the result on success.
///
/// # Safety
/// The path range must be initialized and readable for the call. The output
/// must be writable, aligned and disjoint from the path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_open(path: *const u8, len: usize, mode: u32, out: *mut *mut FileHandle) -> FileStatus {
    if out.is_null() {
        return FileStatus::InvalidArgument;
    }
    let path = match unsafe { read_path(path, len) } {
        Ok(path) => path,
        Err(status) => return status,
    };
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

/// Returns 1 for an existing regular file, 0 otherwise (including invalid paths
/// and metadata errors). As with the standard library, follows symbolic links.
///
/// # Safety
/// A non-null in-range path must be initialized and readable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_is_file(path: *const u8, len: usize) -> u8 {
    u8::from(unsafe { read_path(path, len) }.is_ok_and(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_file())))
}

/// Returns 1 for an existing directory, 0 otherwise (including invalid paths
/// and metadata errors). Follows symbolic links.
///
/// # Safety
/// A non-null in-range path must be initialized and readable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_is_directory(path: *const u8, len: usize) -> u8 {
    u8::from(unsafe { read_path(path, len) }.is_ok_and(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())))
}

/// Creates the directory and any missing ancestors. An existing directory is a
/// success; an existing file in its place is an OS error.
///
/// # Safety
/// A non-null in-range path must be initialized and readable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_create_directory(path: *const u8, len: usize) -> FileStatus {
    let path = match unsafe { read_path(path, len) } {
        Ok(path) => path,
        Err(status) => return status,
    };
    if fs::create_dir_all(path).is_ok() { FileStatus::Ok } else { FileStatus::OsError }
}

/// Writes the current directory as counted UTF-8, without a NUL terminator.
/// On insufficient capacity, writes the required byte count but leaves the
/// buffer untouched. Zero capacity permits a null buffer for sizing. Retrying
/// may require more capacity if the working directory changed in between.
/// Other errors leave both outputs untouched.
///
/// # Safety
/// The buffer must be valid for `capacity` writable bytes if nonzero.
/// The count output must be writable, aligned and disjoint from the buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_current_directory(buffer: *mut u8, capacity: usize, length: *mut usize) -> FileStatus {
    if length.is_null() || capacity > isize::MAX as usize || (capacity != 0 && buffer.is_null()) {
        return FileStatus::InvalidArgument;
    }
    let Ok(path) = std::env::current_dir()
    else {
        return FileStatus::OsError;
    };
    let Some(path) = path.to_str()
    else {
        return FileStatus::InvalidEncoding;
    };
    let bytes = path.as_bytes();
    unsafe { ptr::write(length, bytes.len()) };
    if capacity < bytes.len() {
        return FileStatus::BufferTooSmall;
    }
    // A real OS current directory is nonempty. Keep zero-length copies valid
    // even for the null-buffer sizing form.
    if !bytes.is_empty() {
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
    }
    FileStatus::Ok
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

/// Writes one prefix. Short writes succeed and leave the suffix with the caller.
/// Writes the count on success or OS error (zero on OS error). Leaves it
/// unchanged on invalid arguments. An empty write does not access the buffer.
///
/// # Safety
/// The handle must be open and exclusively accessible for the call. A nonempty
/// buffer must be initialized and readable until return. The output count must
/// be writable, aligned and disjoint from the buffer and handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_write(handle: *mut FileHandle, buffer: *const u8, len: usize, written: *mut usize) -> FileStatus {
    if written.is_null() || len > isize::MAX as usize || (len != 0 && buffer.is_null()) {
        return FileStatus::InvalidArgument;
    }
    let Some(handle) = (unsafe { handle.as_mut() })
    else {
        return FileStatus::InvalidArgument;
    };
    if len == 0 {
        unsafe { ptr::write(written, 0) };
        return FileStatus::Ok;
    }
    let bytes = unsafe { slice::from_raw_parts(buffer, len) };
    loop {
        match handle.0.write(bytes) {
            Ok(count) => {
                unsafe { ptr::write(written, count) };
                return FileStatus::Ok;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            // Write::write guarantees that an error accepted none of this input.
            Err(_) => {
                unsafe { ptr::write(written, 0) };
                return FileStatus::OsError;
            }
        }
    }
}

/// Drains writer buffering without requesting disk durability.
///
/// # Safety
/// The handle must be open and exclusively accessible for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_flush(handle: *mut FileHandle) -> FileStatus {
    let Some(handle) = (unsafe { handle.as_mut() })
    else {
        return FileStatus::InvalidArgument;
    };
    loop {
        match handle.0.flush() {
            Ok(()) => return FileStatus::Ok,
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

/// Lists regular files under `path` matching the glob `pattern`.
///
/// Each result is a full UTF-8 path followed by a NUL byte, in sorted order.
/// When `recursive` is nonzero subdirectories are searched as well. On
/// insufficient capacity the required byte count is written to `length` and
/// the buffer is left untouched; a zero capacity permits a null buffer.
///
/// # Safety
/// The path and pattern ranges must be initialized and readable for the call.
/// A non-null buffer must be writable for `capacity` bytes and the count output
/// must be writable and disjoint from it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_fs_v0_list_directory(
    path: *const u8,
    path_len: usize,
    pattern: *const u8,
    pattern_len: usize,
    recursive: u8,
    buffer: *mut u8,
    capacity: usize,
    length: *mut usize,
) -> FileStatus {
    if length.is_null() || capacity > isize::MAX as usize || (capacity != 0 && buffer.is_null()) {
        return FileStatus::InvalidArgument;
    }
    let path = match unsafe { read_path(path, path_len) } {
        Ok(path) => path,
        Err(status) => return status,
    };
    let pattern = if pattern_len == 0 {
        "*"
    }
    else {
        if pattern.is_null() || pattern_len > isize::MAX as usize {
            return FileStatus::InvalidArgument;
        }
        let bytes = unsafe { slice::from_raw_parts(pattern, pattern_len) };
        let Ok(pattern) = str::from_utf8(bytes) else {
            return FileStatus::InvalidArgument;
        };
        if bytes.contains(&0) {
            return FileStatus::InvalidArgument;
        }
        pattern
    };
    let mut paths = std::collections::BTreeSet::new();
    if unsafe { collect_files(std::path::Path::new(path), pattern, recursive != 0, &mut paths) } != Ok(()) {
        return FileStatus::OsError;
    }
    let encoded: Vec<u8> = paths.iter().flat_map(|path| path.as_bytes().iter().copied().chain(std::iter::once(0))).collect();
    unsafe { ptr::write(length, encoded.len()) };
    if capacity < encoded.len() {
        return FileStatus::BufferTooSmall;
    }
    if !encoded.is_empty() {
        unsafe { ptr::copy_nonoverlapping(encoded.as_ptr(), buffer, encoded.len()) };
    }
    FileStatus::Ok
}

unsafe fn collect_files(
    directory: &std::path::Path,
    pattern: &str,
    recursive: bool,
    output: &mut std::collections::BTreeSet<String>,
) -> Result<(), ()> {
    let entries = fs::read_dir(directory).map_err(|_| ())?;
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let file_type = entry.file_type().map_err(|_| ())?;
        if file_type.is_dir() {
            if recursive {
                unsafe { collect_files(&entry.path(), pattern, recursive, output)? };
            }
        }
        else if file_type.is_file() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(());
            };
            if glob_pattern_matches(pattern, name) {
                let Some(path) = entry.path().to_str().map(str::to_owned) else {
                    return Err(());
                };
                output.insert(path);
            }
        }
    }
    Ok(())
}

fn glob_pattern_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pattern_index, mut name_index) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut retry_name = 0usize;
    while name_index < name.len() {
        if pattern_index < pattern.len() && (pattern[pattern_index] == '?' || pattern[pattern_index] == name[name_index]) {
            pattern_index += 1;
            name_index += 1;
        }
        else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star = Some(pattern_index);
            retry_name = name_index;
            pattern_index += 1;
        }
        else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            retry_name += 1;
            name_index = retry_name;
        }
        else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_operations_distinguish_directories_files_and_invalid_paths() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("nyar-path-{}-{nonce}", std::process::id()));
        let directory = root.join("目录").join("child");
        let path = directory.to_str().unwrap().as_bytes();
        let file = directory.join("file");
        let file_path = file.to_str().unwrap().as_bytes();
        let invalid = b"invalid\0name";
        unsafe {
            assert_eq!(nyar_fs_v0_is_directory(path.as_ptr(), path.len()), 0);
            assert_eq!(nyar_fs_v0_create_directory(path.as_ptr(), path.len()), FileStatus::Ok);
            assert_eq!(nyar_fs_v0_create_directory(path.as_ptr(), path.len()), FileStatus::Ok);
            fs::write(&file, b"content").unwrap();
            assert_eq!(nyar_fs_v0_is_directory(path.as_ptr(), path.len()), 1);
            assert_eq!(nyar_fs_v0_is_file(path.as_ptr(), path.len()), 0);
            assert_eq!(nyar_fs_v0_is_file(file_path.as_ptr(), file_path.len()), 1);
            assert_eq!(nyar_fs_v0_is_directory(file_path.as_ptr(), file_path.len()), 0);
            assert_eq!(nyar_fs_v0_create_directory(file_path.as_ptr(), file_path.len()), FileStatus::OsError);
            assert_eq!(nyar_fs_v0_create_directory(invalid.as_ptr(), invalid.len()), FileStatus::InvalidArgument);
            assert_eq!(nyar_fs_v0_is_file(invalid.as_ptr(), invalid.len()), 0);
        }
        fs::remove_file(file).unwrap();
        fs::remove_dir(directory).unwrap();
        fs::remove_dir(root.join("目录")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn current_directory_reports_exact_capacity_and_does_not_partially_write() {
        let expected = std::env::current_dir().unwrap();
        let expected = expected.to_str().unwrap().as_bytes();
        let mut length = usize::MAX;
        let mut short = vec![0xff; expected.len() - 1];
        let mut output = vec![0xff; expected.len() + 1];
        unsafe {
            assert_eq!(nyar_fs_v0_current_directory(ptr::null_mut(), 1, &mut length), FileStatus::InvalidArgument);
            assert_eq!(length, usize::MAX);
            assert_eq!(nyar_fs_v0_current_directory(ptr::null_mut(), 0, &mut length), FileStatus::BufferTooSmall);
            assert_eq!(length, expected.len());
            assert_eq!(nyar_fs_v0_current_directory(short.as_mut_ptr(), short.len(), &mut length), FileStatus::BufferTooSmall);
            assert_eq!(length, expected.len());
            assert!(short.iter().all(|byte| *byte == 0xff));
            assert_eq!(nyar_fs_v0_current_directory(output.as_mut_ptr(), expected.len(), &mut length), FileStatus::Ok);
            assert_eq!(&output[..length], expected);
            assert_eq!(output[length], 0xff);
        }
    }

    #[test]
    fn lists_files_with_glob_and_recursion_using_counted_output() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("nyar-list-{}-{nonce}", std::process::id()));
        let nested = root.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("a.v"), b"a").unwrap();
        fs::write(root.join("b.txt"), b"b").unwrap();
        fs::write(nested.join("c.v"), b"c").unwrap();
        let root_path = root.to_str().unwrap().as_bytes();
        let star = b"*";
        let v_pattern = b"*.v";
        let mut length = usize::MAX;
        let mut small = vec![0xffu8; 1];
        unsafe {
            assert_eq!(
                nyar_fs_v0_list_directory(root_path.as_ptr(), root_path.len(), star.as_ptr(), star.len(), 0, ptr::null_mut(), 0, &mut length),
                FileStatus::BufferTooSmall
            );
            assert!(length > 0);
            assert_eq!(
                nyar_fs_v0_list_directory(root_path.as_ptr(), root_path.len(), star.as_ptr(), star.len(), 0, small.as_mut_ptr(), small.len(), &mut length),
                FileStatus::BufferTooSmall
            );
            assert_eq!(small, vec![0xff]);
            let mut output = vec![0u8; length];
            assert_eq!(
                nyar_fs_v0_list_directory(root_path.as_ptr(), root_path.len(), star.as_ptr(), star.len(), 0, output.as_mut_ptr(), output.len(), &mut length),
                FileStatus::Ok
            );
            let listed: Vec<&str> = output[..length].split(|byte| *byte == 0).filter(|part| !part.is_empty()).map(|part| str::from_utf8(part).unwrap()).collect();
            assert_eq!(listed.len(), 2);
            assert!(listed.iter().any(|path| path.ends_with("a.v")));
            assert!(listed.iter().any(|path| path.ends_with("b.txt")));
            let mut recursive_length = 0usize;
            assert_eq!(
                nyar_fs_v0_list_directory(root_path.as_ptr(), root_path.len(), v_pattern.as_ptr(), v_pattern.len(), 1, ptr::null_mut(), 0, &mut recursive_length),
                FileStatus::BufferTooSmall
            );
            let mut recursive = vec![0u8; recursive_length];
            assert_eq!(
                nyar_fs_v0_list_directory(root_path.as_ptr(), root_path.len(), v_pattern.as_ptr(), v_pattern.len(), 1, recursive.as_mut_ptr(), recursive.len(), &mut recursive_length),
                FileStatus::Ok
            );
            let listed: Vec<&str> = recursive[..recursive_length]
                .split(|byte| *byte == 0)
                .filter(|part| !part.is_empty())
                .map(|part| str::from_utf8(part).unwrap())
                .collect();
            assert_eq!(listed.len(), 2);
            assert!(listed.iter().any(|path| path.ends_with("a.v")));
            assert!(listed.iter().any(|path| path.ends_with("c.v")));
            let missing = root.join("missing");
            let missing = missing.to_str().unwrap().as_bytes();
            assert_eq!(
                nyar_fs_v0_list_directory(missing.as_ptr(), missing.len(), star.as_ptr(), star.len(), 0, ptr::null_mut(), 0, &mut length),
                FileStatus::OsError
            );
        }
        fs::remove_file(root.join("a.v")).unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        fs::remove_file(nested.join("c.v")).unwrap();
        fs::remove_dir(nested).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn writes_binary_data_and_reports_the_accepted_count() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("nyar-file-write-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let file_path = directory.join("artifact.bin");
        let path = file_path.to_str().unwrap().as_bytes();
        let payload = [0, 13, 10, 127, 128, 255];
        let mut file = ptr::null_mut();
        let mut written = usize::MAX;
        // Each handle is closed exactly once before it is replaced.
        unsafe {
            assert_eq!(nyar_fs_v0_open(path.as_ptr(), path.len(), 1, &mut file), FileStatus::Ok);
            assert_eq!(nyar_fs_v0_write(file, ptr::null(), 1, &mut written), FileStatus::InvalidArgument);
            assert_eq!(written, usize::MAX);
            assert_eq!(nyar_fs_v0_write(file, ptr::null(), 0, &mut written), FileStatus::Ok);
            assert_eq!(written, 0);
            let mut remaining = payload.as_slice();
            while !remaining.is_empty() {
                assert_eq!(nyar_fs_v0_write(file, remaining.as_ptr(), remaining.len(), &mut written), FileStatus::Ok);
                assert!(written != 0);
                remaining = &remaining[written..];
            }
            assert_eq!(nyar_fs_v0_flush(file), FileStatus::Ok);
            assert_eq!(nyar_fs_v0_close(file), FileStatus::Ok);
            assert_eq!(nyar_fs_v0_open(path.as_ptr(), path.len(), 0, &mut file), FileStatus::Ok);
            written = usize::MAX;
            assert_eq!(nyar_fs_v0_write(file, payload.as_ptr(), payload.len(), &mut written), FileStatus::OsError);
            assert_eq!(written, 0);
            assert_eq!(nyar_fs_v0_close(file), FileStatus::Ok);
        }
        assert_eq!(std::fs::read(&file_path).unwrap(), payload);
        std::fs::remove_file(file_path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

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
