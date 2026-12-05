//! Nonblocking pipe I/O for bounded executions.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Limit {
    pub(super) deadline: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Limit {
    pub(super) fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn remaining(&self) -> io::Result<Duration> {
        if self.cancelled.load(Ordering::Acquire) {
            // A read cancelled with a buffered partial line must not look
            // like EOF to a consumer. Interrupted would cause a retry.
            return Err(io::Error::other("process pipe cancelled"));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }
}

pub(super) struct Cancellable<P> {
    pipe: P,
    limit: Limit,
}

impl<P: AsRawFd> Cancellable<P> {
    pub(super) fn new(pipe: P, limit: Limit) -> io::Result<Self> {
        let fd = pipe.as_raw_fd();
        // SAFETY: both calls use a live descriptor borrowed from the pipe.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags == -1 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { pipe, limit })
    }

    pub(super) fn into_inner(self) -> P {
        self.pipe
    }

    fn with_ready<T>(
        &mut self,
        events: libc::c_short,
        mut io: impl FnMut(&mut P) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut descriptor = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events,
            revents: 0,
        };
        loop {
            let remaining = self.limit.remaining()?;
            match io(&mut self.pipe) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => {
                    // Cleanup can close the peer during this call, and the
                    // deadline can pass while the supervisor is observing.
                    self.limit.remaining()?;
                    return result;
                }
            }
            let millis = remaining.as_millis().clamp(1, 100) as libc::c_int;
            // SAFETY: poll borrows one initialized descriptor owned by this pipe.
            if unsafe { libc::poll(&mut descriptor, 1, millis) } == -1 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

impl<P: Read + AsRawFd> Read for Cancellable<P> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.with_ready(libc::POLLIN, |pipe| pipe.read(buffer))
    }
}

impl<P: Write + AsRawFd> Write for Cancellable<P> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.with_ready(libc::POLLOUT, |pipe| pipe.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}
