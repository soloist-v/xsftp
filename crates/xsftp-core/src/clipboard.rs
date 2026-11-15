use std::sync::{Arc, Mutex};

use crate::model::{ClipItem, ClipOp, Clipboard};

#[derive(Clone)]
pub struct ClipboardStore {
    inner: Arc<Mutex<Clipboard>>,
}

impl ClipboardStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Clipboard::empty())),
        }
    }

    pub fn set(&self, op: ClipOp, items: Vec<ClipItem>) {
        *lock(&self.inner) = Clipboard { op, items };
    }

    pub fn get(&self) -> Clipboard {
        lock(&self.inner).clone()
    }

    pub fn clear(&self) {
        *lock(&self.inner) = Clipboard::empty();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}
