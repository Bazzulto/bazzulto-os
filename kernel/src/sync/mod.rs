// sync/mod.rs — Kernel synchronisation primitives.
//
// A ticket spinlock for short critical sections that never sleep, and a
// sleeping mutex for state held across disk I/O.
// IRQ-save wrappers will be added here when SMP bring-up requires them.

pub mod mutex;
pub mod spinlock;

pub use mutex::Mutex;
pub use mutex::MutexGuard;
pub use spinlock::SpinLock;
pub use spinlock::SpinLockGuard;
