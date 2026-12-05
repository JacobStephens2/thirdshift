//! Nonblocking pipe I/O for bounded executions.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct Cancellable<P> {
    pipe: P,
    cancelled: Arc<AtomicBool>,
}

impl<P: AsRawFd> Cancellable<P> {
    pub(super) fn new(pipe: P, cancelled: Arc<AtomicBool>) -> io::Result<Self> {
        let fd = pipe.as_raw_fd();
        // SAFETY: both calls use a live descriptor borrowed from the pipe.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags == -1 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { pipe, cancelled })
    }

    pub(super) fn into_inner(self) -> P {
        self.pipe
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            // A read cancelled with a buffered partial line must not look
            // like EOF to a consumer. Interrupted would cause a retry.
            return Err(io::Error::other("process pipe cancelled"));
        }
        Ok(())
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
            self.check_cancelled()?;
            match io(&mut self.pipe) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            // SAFETY: poll borrows one initialized descriptor owned by this pipe.
            if unsafe { libc::poll(&mut descriptor, 1, 100) } == -1 {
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
        let read = self.with_ready(libc::POLLIN, |pipe| pipe.read(buffer))?;
        if read == 0 {
            self.check_cancelled()?;
        }
        Ok(read)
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
