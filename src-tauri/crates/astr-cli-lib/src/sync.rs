use std::sync::{LockResult, Mutex, MutexGuard, RwLock, RwLockWriteGuard};

fn recover_poison<T>(result: LockResult<T>, name: &str, lock_kind: &str) -> T {
    match result {
        Ok(guard) => guard,
        Err(e) => {
            log::warn!("{name} {lock_kind} poisoned, recovering inner state");
            e.into_inner()
        }
    }
}

pub fn lock_mutex_recover<'a, T>(lock: &'a Mutex<T>, name: &str) -> MutexGuard<'a, T> {
    recover_poison(lock.lock(), name, "mutex")
}

pub fn write_lock_recover<'a, T>(lock: &'a RwLock<T>, name: &str) -> RwLockWriteGuard<'a, T> {
    recover_poison(lock.write(), name, "write lock")
}
