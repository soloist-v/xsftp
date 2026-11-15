#[cfg(all(feature = "legacy", not(feature = "native")))]
use std::collections::VecDeque;
#[cfg(all(feature = "legacy", not(feature = "native")))]
use std::sync::Mutex;
use std::sync::OnceLock;

use tokio::runtime::Runtime;
#[cfg(all(feature = "legacy", not(feature = "native")))]
use xsftp_core::Core;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
#[cfg(all(feature = "legacy", not(feature = "native")))]
static CORE: OnceLock<std::sync::Arc<Core>> = OnceLock::new();
#[cfg(all(feature = "legacy", not(feature = "native")))]
static PENDING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn install_core(core: std::sync::Arc<Core>) {
    let _ = CORE.set(core);
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn core() -> &'static Core {
    CORE.get().expect("core services").as_ref()
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn push_pending(id: String) {
    PENDING
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .push_back(id);
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn pop_pending() -> Option<String> {
    PENDING
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .pop_front()
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn drain_pending() -> Vec<String> {
    PENDING
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .drain(..)
        .collect()
}
