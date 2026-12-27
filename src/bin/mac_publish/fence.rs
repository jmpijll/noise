//! The parent can revoke media even if stdin or the Tokio runtime is stalled.
//! Read the separate pipe synchronously at submission, never via a queued task.
use std::{
    fs::File,
    io::{self, Read},
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct SourceFence(Option<Arc<Mutex<Source>>>);

struct Source {
    pipe: File,
    generation: u64,
}

impl SourceFence {
    #[cfg(all(unix, not(test)))]
    pub fn inherit() -> io::Result<Self> {
        use std::os::fd::{AsFd, AsRawFd};
        let fd = io::stderr().as_fd().try_clone_to_owned()?;
        let fence = Self::from_pipe(fd.into())?;
        // Restore the old stderr destination before any transport diagnostics.
        let null = File::options().write(true).open("/dev/null")?;
        // SAFETY: the parent reserved fd 2 for startup. The cloned reader
        // above stays alive when dup2 replaces that descriptor.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fence)
    }

    #[cfg(unix)]
    pub fn from_pipe(pipe: File) -> io::Result<Self> {
        use std::os::{fd::AsRawFd, unix::fs::FileTypeExt};
        // SAFETY: pipe owns a live descriptor. Only the helper reads this end.
        let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
        if !pipe.metadata()?.file_type().is_fifo() || flags & libc::O_ACCMODE != libc::O_RDONLY {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Some(Arc::new(Mutex::new(Source {
            pipe,
            generation: 0,
        })))))
    }

    pub fn allows(&self, generation: u64) -> bool {
        let Some(source) = &self.0 else {
            // In-process test fixtures without a parent have one fixed source.
            return generation == 0;
        };
        let Ok(mut source) = source.lock() else {
            return false;
        };
        let mut pulses = [0; 128];
        loop {
            match source.pipe.read(&mut pulses) {
                Ok(0) => return false,
                Ok(n) => source.generation += n as u64,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return generation == source.generation;
                }
                Err(_) => return false,
            }
        }
    }

    /// Check scheduled work on first poll and on every wake after backpressure.
    pub async fn submit<T>(&self, generation: u64, send: impl Future<Output = T>) -> Option<T> {
        let mut send = std::pin::pin!(send);
        std::future::poll_fn(|cx| {
            if self.allows(generation) {
                send.as_mut().poll(cx).map(Some)
            } else {
                std::task::Poll::Ready(None)
            }
        })
        .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::Write, os::fd::OwnedFd};

    #[tokio::test]
    async fn revoked_scheduled_and_suspended_sends_never_submit() -> io::Result<()> {
        let (reader, mut revoke) = io::pipe()?;
        let fence = SourceFence::from_pipe(OwnedFd::from(reader).into())?;
        let queued = fence.submit(0, async { panic!("stale send started") });
        let mut started = false;
        let blocked = std::future::poll_fn(|cx| {
            assert!(!started, "stale write retried");
            started = true;
            revoke.write_all(&[1, 1]).unwrap();
            cx.waker().wake_by_ref();
            std::task::Poll::<()>::Pending
        });
        assert_eq!(fence.submit(0, blocked).await, None);
        assert!(started);
        assert_eq!(queued.await, None);
        assert!(!fence.allows(1));
        assert_eq!(fence.submit(2, async { 7 }).await, Some(7));
        drop(revoke);
        assert!(!fence.allows(2));
        Ok(())
    }
}
