//! The Demo's Locks Surface: the machine's locks are whatever a test or a scenario set.

use keitora_surfaces::machine_locks::{Locks, MachineLocks};
use keitora_surfaces::BackendFuture;

use crate::mock::Demo;

impl Locks for Demo {
    fn machine_locks(&self) -> BackendFuture<MachineLocks> {
        self.read(|st| st.machine_locks.clone())
    }
}

impl Demo {
    /// What the next read of the machine's locks answers.
    pub fn set_machine_locks(&self, locks: MachineLocks) {
        self.inner.mutate(|st| st.machine_locks = locks);
    }
}
