//! Boost 自有动态库加载最小封装。

#![warn(missing_docs)]

use std::{
    ffi::{CStr, CString, c_char, c_void},
    fmt::{Display, Formatter},
    marker::PhantomData,
    ops::Deref,
    path::Path,
};

/// 动态库加载或符号解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// 已打开的动态库句柄；drop 时卸载。
pub struct Library {
    handle: *mut c_void,
}

// SAFETY: 动态库句柄可在进程内跨线程共享；符号解析由调用方保证线程安全。
unsafe impl Send for Library {}
// SAFETY: 同上。
unsafe impl Sync for Library {}

impl Library {
    /// 打开指定路径或平台搜索名对应的动态库。
    ///
    /// # Safety
    ///
    /// 动态库构造/析构函数会在加载与卸载时执行，调用方需保证目标库可信。
    pub unsafe fn new<P: AsRef<Path>>(filename: P) -> Result<Self, Error> {
        let path = filename.as_ref();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
            }
            // SAFETY: 宽字符串以 NUL 结尾且在调用期间存活。
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                return Err(Error::new(format!("failed to load `{}`: {}", path.display(), std::io::Error::last_os_error())));
            }
            Ok(Self { handle })
        }
        #[cfg(unix)]
        {
            let text = path.to_str().ok_or_else(|| Error::new(format!("library path is not UTF-8: {}", path.display())))?;
            let c_path = CString::new(text).map_err(|_| Error::new("library path contains interior NUL"))?;
            // SAFETY: 路径以 NUL 结尾；句柄所有权由 Self 持有。
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
            if handle.is_null() {
                let detail = last_dl_error();
                return Err(Error::new(format!("failed to load `{}`: {detail}", path.display())));
            }
            Ok(Self { handle })
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = path;
            Err(Error::new("dynamic library loading is unsupported on this target"))
        }
    }

    /// 解析导出符号。
    ///
    /// # Safety
    ///
    /// 调用方需保证 `T` 与符号真实 ABI 签名一致。
    pub unsafe fn get<T>(&self, symbol: &[u8]) -> Result<Symbol<'_, T>, Error> {
        // 兼容 libloading 的调用习惯：允许调用方传入带单个结尾 NUL 的符号字节串。
        let symbol = symbol.strip_suffix(b"\0").unwrap_or(symbol);
        let name = CString::new(symbol).map_err(|_| Error::new("symbol name contains interior NUL"))?;
        #[cfg(windows)]
        let address = {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
            }
            // SAFETY: 符号名以 NUL 结尾且句柄有效。
            unsafe { GetProcAddress(self.handle, name.as_ptr()) }
        };
        #[cfg(unix)]
        let address = {
            // SAFETY: 句柄有效且符号名以 NUL 结尾。
            unsafe { dlsym(self.handle, name.as_ptr()) }
        };
        #[cfg(not(any(windows, unix)))]
        let address = std::ptr::null_mut();
        if address.is_null() {
            return Err(Error::new(format!("symbol `{}` not found", String::from_utf8_lossy(symbol))));
        }
        // SAFETY: `T` 为函数指针等指针大小类型，由调用方保证签名匹配。
        let inner = unsafe { std::mem::transmute_copy::<*mut c_void, T>(&address) };
        Ok(Symbol { inner, _library: PhantomData })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn FreeLibrary(module: *mut c_void) -> i32;
            }
            // SAFETY: 句柄由 LoadLibraryW 创建且只释放一次。
            unsafe { FreeLibrary(self.handle) };
        }
        #[cfg(unix)]
        {
            // SAFETY: 句柄由 dlopen 创建且只释放一次。
            unsafe { dlclose(self.handle) };
        }
    }
}

/// 已解析符号，解引用即得到目标函数指针/数据指针。
pub struct Symbol<'library, T> {
    inner: T,
    _library: PhantomData<&'library Library>,
}

impl<T> Deref for Symbol<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

#[cfg(unix)]
const RTLD_LAZY: i32 = 1;
#[cfg(unix)]
const RTLD_LOCAL: i32 = 0;

#[cfg_attr(target_os = "linux", link(name = "dl"))]
#[cfg(unix)]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> i32;
    fn dlerror() -> *const c_char;
}

#[cfg(unix)]
fn last_dl_error() -> String {
    // SAFETY: dlerror 返回内部维护的错误字符串或空指针。
    let ptr = unsafe { dlerror() };
    if ptr.is_null() {
        "unknown dynamic loader error".to_string()
    }
    else {
        // SAFETY: 非空指针指向 NUL 结尾字符串。
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn missing_library_reports_error() {
        let error = unsafe { Library::new("/definitely/not/a/library.so") }.err().expect("missing library must fail");
        assert!(error.to_string().contains("failed to load"));
    }
}
