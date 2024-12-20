//! 进程内的库打开归属登记表：共享打开、库实例身份与资源存活归引擎资源管理。
//!
//! 文件库是单写者：一个句柄持有排他锁直到释放。本登记表是这一归属关系在
//! 进程内的权威：同一路径第二次独占打开在撞操作系统锁之前就被判定为
//! [`Error::Busy`]；共享打开按规范化路径复用同一个存活句柄。
//!
//! 登记项只持弱引用存活令牌：句柄释放后无需显式注销，下一次打开即回收。

use std::{
    any::Any,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};

use database_types::Error;

/// 一个规范化路径上登记在册的存活句柄。
struct OpenEntry {
    /// 持有者存活期间登记项可观察：登记表只存弱引用，持有者存强引用。
    live: Weak<()>,
    /// 经共享打开登记的句柄；独占打开没有这一项。
    shared: Option<Weak<dyn Any + Send + Sync>>,
}

/// 以规范化路径为键的进程级归属表。
static OPEN: LazyLock<Mutex<HashMap<PathBuf, OpenEntry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn registry() -> std::sync::MutexGuard<'static, HashMap<PathBuf, OpenEntry>> {
    OPEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 回收持有者已释放句柄的登记项。
fn prune(entries: &mut HashMap<PathBuf, OpenEntry>) {
    entries.retain(|_, entry| entry.live.strong_count() > 0);
}

/// 第二次打开撞上存活归属时报的错误。
fn busy(key: &Path) -> Error {
    Error::Busy { path: key.display().to_string(), mode: "writer" }
}

/// 打开路径的规范化登记键，容忍文件尚不存在。
pub fn canonical_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    match parent.canonicalize() {
        Ok(parent) => path.file_name().map(|name| parent.join(name)).unwrap_or(parent),
        Err(_) => path.to_path_buf(),
    }
}

/// 为独占打开预留登记键，返回句柄整个生命周期都要保活的存活令牌。
///
/// 键上已有存活归属时报 [`Error::Busy`]。预留之后若句柄构建失败，调用方用
/// [`release`] 回滚预留；构建成功则把令牌存进句柄，随句柄释放自然失效。
pub fn reserve_exclusive(key: &Path) -> Result<Arc<()>, Error> {
    let mut entries = registry();
    prune(&mut entries);
    if entries.contains_key(key) {
        return Err(busy(key));
    }
    // 先占键再建连接：并发的第二次打开会看到存活登记项，而不是去撞底层锁。
    let live = Arc::new(());
    entries.insert(key.to_path_buf(), OpenEntry { live: Arc::downgrade(&live), shared: None });
    Ok(live)
}

/// 共享打开预留的结果。
pub enum SharedReservation<T: Any + Send + Sync> {
    /// 路径上已有存活的共享句柄，直接复用。
    Reused(Arc<T>),
    /// 键原本空闲，现已预留：令牌存进新建句柄，句柄就绪后调用 [`publish_shared`]。
    Reserved(Arc<()>),
}

/// 为共享打开预留或复用 `key` 的登记项，句柄类型由 `T` 决定。
///
/// 存活的共享句柄可升回 `T` 时直接返回；路径被独占句柄（或别种类型的共享
/// 句柄）持有时报 [`Error::Busy`]。
pub fn reserve_shared<T: Any + Send + Sync>(key: &Path) -> Result<SharedReservation<T>, Error> {
    let mut entries = registry();
    prune(&mut entries);
    if let Some(entry) = entries.get(key) {
        if let Some(handle) = entry.shared.as_ref().and_then(Weak::upgrade) {
            return match handle.downcast::<T>() {
                Ok(handle) => Ok(SharedReservation::Reused(handle)),
                Err(_) => Err(busy(key)),
            };
        }
        return Err(busy(key));
    }
    let live = Arc::new(());
    entries.insert(key.to_path_buf(), OpenEntry { live: Arc::downgrade(&live), shared: None });
    Ok(SharedReservation::Reserved(live))
}

/// 登记新建的共享句柄，之后的共享打开按 `key` 复用它。
///
/// 只在 [`reserve_shared`] 返回 [`SharedReservation::Reserved`] 之后有意义。
pub fn publish_shared<T: Any + Send + Sync>(key: &Path, handle: &Arc<T>) {
    let mut entries = registry();
    if let Some(entry) = entries.get_mut(key) {
        let typed = Arc::clone(handle);
        let erased: Arc<dyn Any + Send + Sync> = typed;
        entry.shared = Some(Arc::downgrade(&erased));
    }
}

/// 回滚一次预留（句柄构建失败时调用）。
pub fn release(key: &Path) {
    let mut entries = registry();
    entries.remove(key);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Handle {
        _live: Arc<()>,
    }

    struct OtherHandle {
        _live: Arc<()>,
    }

    #[test]
    fn exclusive_reservation_blocks_until_released() {
        let key = PathBuf::from("unit-open-exclusive.yydx");
        let live = reserve_exclusive(&key).expect("first reserve");
        assert!(matches!(reserve_exclusive(&key), Err(Error::Busy { .. })), "第二次独占打开必须被拒");
        assert!(matches!(reserve_shared::<Handle>(&key), Err(Error::Busy { .. })), "共享打开不得加入独占持有者");
        drop(live);
        release(&key);
        let live = reserve_exclusive(&key).expect("回滚后可重开");
        release(&key);
        drop(live);
    }

    #[test]
    fn dead_entries_are_pruned_on_next_open() {
        let key = PathBuf::from("unit-open-prune.yydx");
        let live = reserve_exclusive(&key).expect("reserve");
        drop(live);
        let live = reserve_exclusive(&key).expect("令牌释放后路径可重开");
        release(&key);
        drop(live);
    }

    #[test]
    fn shared_reservation_reuses_the_live_handle() {
        let key = PathBuf::from("unit-open-shared.yydx");
        let live = match reserve_shared::<Handle>(&key).expect("first reserve") {
            SharedReservation::Reserved(live) => live,
            SharedReservation::Reused(_) => panic!("路径原本空闲"),
        };
        let handle = Arc::new(Handle { _live: live });
        publish_shared(&key, &handle);
        match reserve_shared::<Handle>(&key).expect("shared reuse") {
            SharedReservation::Reused(other) => assert!(Arc::ptr_eq(&handle, &other), "同一共享句柄被复用"),
            SharedReservation::Reserved(_) => panic!("存活的共享句柄必须被复用"),
        }
        // 别种类型的共享打开撞不上这个句柄。
        assert!(matches!(reserve_shared::<OtherHandle>(&key), Err(Error::Busy { .. })), "类型不符时报忙");
        drop(handle);
        match reserve_shared::<Handle>(&key).expect("released path reopens") {
            SharedReservation::Reserved(live) => {
                release(&key);
                drop(live);
            }
            SharedReservation::Reused(_) => panic!("已释放句柄不得复用"),
        }
    }

    #[test]
    fn canonical_key_resolves_an_existing_file() {
        let file = std::env::temp_dir().join("unit-open-canonical.yydx");
        std::fs::write(&file, b"").expect("write fixture");
        let key = canonical_key(&file);
        assert_eq!(key, file.canonicalize().expect("canonical"));
        let missing = std::env::temp_dir().join("unit-open-missing-dir-42").join("x.yydx");
        assert_eq!(canonical_key(&missing), missing, "不可规范化的路径按原样作键");
        let _ = std::fs::remove_file(&file);
    }
}
