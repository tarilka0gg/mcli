pub mod http_source;
pub mod icy;
pub(crate) mod tags;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cancel flag that fires when its owner is dropped.
#[derive(Default)]
pub struct CancelOnDrop(Arc<AtomicBool>);

impl CancelOnDrop {
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.cancel();
    }
}
