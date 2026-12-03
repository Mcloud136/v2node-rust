//! Small global buffer pool for relay pumps.
//!
//! Reusing the per-direction relay buffers removes steady-state allocations
//! without changing the in-use memory (each session still holds its buffers;
//! the pool only caps idle spares at `MAX_POOLED_BUFFERS`).

use parking_lot::Mutex;
use std::sync::OnceLock;

const MAX_POOLED_BUFFERS: usize = 128;

struct Pool {
    buffers: Vec<Vec<u8>>,
}

fn pool() -> &'static Mutex<Pool> {
    static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(Pool {
            buffers: Vec::new(),
        })
    })
}

/// RAII relay buffer returned to the pool on drop.
pub struct PooledBuffer {
    buf: Option<Vec<u8>>,
}

impl PooledBuffer {
    #[must_use]
    pub fn acquire(size: usize) -> Self {
        let size = size.max(1024);
        let mut guard = pool().lock();
        let index = guard.buffers.iter().position(|buffer| buffer.len() == size);
        let buffer = match index {
            Some(index) => guard.buffers.swap_remove(index),
            None => vec![0u8; size],
        };
        drop(guard);
        Self { buf: Some(buffer) }
    }
}

impl std::ops::Deref for PooledBuffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.buf.as_deref().unwrap_or_default()
    }
}

impl std::ops::DerefMut for PooledBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.buf.as_deref_mut().unwrap_or_default()
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        if let Some(buffer) = self.buf.take() {
            let mut guard = pool().lock();
            if guard.buffers.len() < MAX_POOLED_BUFFERS {
                guard.buffers.push(buffer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_buffers_are_reused_with_the_requested_size() {
        let buffer = PooledBuffer::acquire(4096);
        assert_eq!(buffer.len(), 4096);
        let pointer = buffer.as_ptr();
        drop(buffer);
        let reused = PooledBuffer::acquire(4096);
        assert_eq!(reused.len(), 4096);
        assert_eq!(reused.as_ptr(), pointer, "buffer should come from the pool");
        // Different size allocates separately.
        let other = PooledBuffer::acquire(2048);
        assert_eq!(other.len(), 2048);
    }
}
