//! A mock type implementing [`Read`] and [`Write`].
//!
//! # Overview
//!
//! Provides a type that implements [`Read`] + [`Write`] that can be configured
//! to handle an arbitrary sequence of read and write operations. This is useful
//! for writing unit tests for networking services as using an actual network
//! type is fairly non deterministic.
//!
//! # Usage
//!
//! Add the following to your `Cargo.toml`
//!
//! ```toml
//! [dependencies]
//! mock-io = { git = "https://github.com/carllerche/mock-io" }
//! ```
//!
//! Then use it in your project. For example, a test could be written:
//!
//! ```
//! extern crate mock_io;
//!
//! use mock_io::{Builder, Mock};
//! use std::io::{Read, Write};
//!
//! # /*
//! #[test]
//! # */
//! fn test_io() {
//!     let mut mock = Builder::new()
//!         .write(b"ping")
//!         .read(b"pong")
//!         .build();
//!
//!    let n = mock.write(b"ping").unwrap();
//!    assert_eq!(n, 4);
//!
//!    let mut buf = vec![];
//!    mock.read_to_end(&mut buf).unwrap();
//!
//!    assert_eq!(buf, b"pong");
//! }
//! # pub fn main() {
//! # test_io();
//! # }
//! ```
//!
//! Attempting to write data that the mock isn't expected will result in a
//! panic.
//!
//! # `io-dump` dump files
//!
//! `Mock` can also be configured from an `io-dump` file. By doing this, the
//! mock value will replay a previously recorded behavior. This is useful for
//! collecting a scenario from the real world and replying it as part of a test.
//!
//! [`Read`]: https://doc.rust-lang.org/std/io/trait.Read.html
//! [`Write`]: https://doc.rust-lang.org/std/io/trait.Write.html

use std::collections::VecDeque;
use std::time::{Duration, Instant};
use std::{cmp, io};

/// An I/O handle that follows a predefined script.
///
/// This value is created by `Builder` and implements `Read + `Write`. It
/// follows the scenario described by the builder and panics otherwise.
#[derive(Debug)]
pub struct Mock {
    inner: Inner,
}

/// Builds `Mock` instances.
#[derive(Debug, Clone, Default)]
pub struct Builder {
    // Sequence of actions for the Mock to take
    actions: VecDeque<Action>,
}

#[derive(Clone)]
enum Action {
    Read(Vec<u8>),
    Write(Vec<u8>),
    Wait(Duration),
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Action::Read(items) => write!(f, "Action Read b\"{}\"", items.escape_ascii()),
            Action::Write(items) => write!(f, "Action Write b\"{}\"", items.escape_ascii()),
            Action::Wait(duration) => write!(f, "Action Duration {:?}", duration),
        }
    }
}

#[derive(Debug)]
struct Inner {
    actions: VecDeque<Action>,
    waiting: Option<Instant>,
}

#[derive(Debug)]
pub struct AssertError {
    pub src: Vec<u8>,
    pub expected: Vec<u8>,
}

impl std::fmt::Display for AssertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Diff: {} <<>> {}",
            &self.src.escape_ascii(),
            &self.expected.escape_ascii()
        )
    }
}

impl std::error::Error for AssertError {}

impl From<AssertError> for io::Error {
    fn from(err: AssertError) -> io::Error {
        io::Error::other(err)
    }
}

impl Builder {
    /// Return a new, empty `Builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sequence a `read` operation.
    ///
    /// The next operation in the mock's script will be to expect a `read` call
    /// and return `buf`.
    pub fn read(&mut self, buf: &[u8]) -> &mut Self {
        self.actions.push_back(Action::Read(buf.into()));
        self
    }

    /// Sequence a `write` operation.
    ///
    /// The next operation in the mock's script will be to expect a `write`
    /// call.
    pub fn write(&mut self, buf: &[u8]) -> &mut Self {
        self.actions.push_back(Action::Write(buf.into()));
        self
    }

    /// Sequence a wait.
    ///
    /// The next operation in the mock's script will be to wait without doing so
    /// for `duration` amount of time.
    pub fn wait(&mut self, duration: Duration) -> &mut Self {
        let duration = cmp::max(duration, Duration::from_millis(1));
        self.actions.push_back(Action::Wait(duration));
        self
    }

    /// Build a `Mock` value according to the defined script.
    pub fn build(&mut self) -> Mock {
        self.clone().into()
    }
}

impl From<Builder> for Mock {
    fn from(src: Builder) -> Mock {
        Mock {
            inner: Inner {
                actions: src.actions,
                waiting: None,
            },
        }
    }
}

impl Mock {
    fn sync_read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        use std::thread;

        loop {
            match self.inner.read(dst) {
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if let Some(rem) = self.inner.remaining_wait() {
                        thread::sleep(rem);
                    } else {
                        // We've entered a dead lock scenario. The peer expects
                        // a write but we are reading.
                        panic!(
                            "mock_io::Mock expects write {:?} but currently blocked in read",
                            self.inner.action().unwrap()
                        );
                    }
                }
                ret => return ret,
            }
        }
    }

    fn sync_write(&mut self, src: &[u8]) -> io::Result<usize> {
        match self.inner.write(src) {
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                panic!("mock_io::Mock not currently expecting a write");
            }
            ret => ret,
        }
    }
}

impl Inner {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        match self.action() {
            Some(&mut Action::Read(ref mut data)) => {
                // Figure out how much to copy
                let n = cmp::min(dst.len(), data.len());

                // Copy the data into the `dst` slice
                dst[..n].copy_from_slice(&data[..n]);

                // Drain the data from the source
                data.drain(..n);

                // Return the number of bytes read
                Ok(n)
            }
            Some(_) => {
                // Either waiting or expecting a write
                Err(io::ErrorKind::WouldBlock.into())
            }
            None => Ok(0),
        }
    }

    fn write(&mut self, mut src: &[u8]) -> io::Result<usize> {
        let mut ret = 0;

        if self.action().is_none() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }

        for i in 0..self.actions.len() {
            if let Action::Write(ref mut expect) = self.actions[i] {
                let n = cmp::min(src.len(), expect.len());

                if src[..n] != expect[..n] {
                    let mut src_copy: Vec<u8> = Vec::with_capacity(src.len());
                    src_copy.extend(src);
                    let mut expected_copy: Vec<u8> = Vec::with_capacity(expect.len());
                    expected_copy.extend(&*expect);

                    return Err(AssertError {
                        src: src_copy,
                        expected: expected_copy,
                    }
                    .into());
                };

                // Drop data that was matched
                expect.drain(..n);
                src = &src[n..];

                ret += n;

                if src.is_empty() {
                    return Ok(ret);
                }
            }

            // TODO: remove write
        }

        if ret == 0 {
            panic!("not expecting write, next action {:?}", self.actions);
        }

        Ok(ret)
    }

    fn remaining_wait(&mut self) -> Option<Duration> {
        match self.action() {
            Some(&mut Action::Wait(dur)) => Some(dur),
            _ => None,
        }
    }

    fn action(&mut self) -> Option<&mut Action> {
        loop {
            if self.actions.is_empty() {
                return None;
            }

            match self.actions[0] {
                Action::Read(ref mut data) => {
                    if !data.is_empty() {
                        break;
                    }
                }
                Action::Write(ref mut data) => {
                    if !data.is_empty() {
                        break;
                    }
                }
                Action::Wait(ref mut dur) => {
                    if let Some(until) = self.waiting {
                        let now = Instant::now();

                        if now < until {
                            break;
                        }
                    } else {
                        self.waiting = Some(Instant::now() + *dur);
                        break;
                    }
                }
            }

            self.actions.pop_front();
        }

        self.actions.front_mut()
    }
}

impl io::Read for Mock {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.sync_read(dst)
    }
}

impl io::Write for Mock {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        self.sync_write(src)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(feature = "io-dump")]
mod io_dump {
    extern crate io_dump;

    use self::io_dump::{Direction, Packets};
    use crate::Builder;

    use std::io;
    use std::path::Path;
    use std::time::Duration;

    impl Builder {
        /// Open an `io-dump` file and return a new `Builder` representing the
        /// order of operations defined in the file.
        pub fn open<P: AsRef<Path>>(path: P) -> io::Result<Self> {
            let file = io_dump::open(path)?;
            Ok(Self::from_packets(file))
        }

        /// Return a new `Builder` set to reply the order of operations defined
        /// in `Packets`.
        pub fn from_packets<T: io::Read>(packets: Packets<T>) -> Self {
            let mut ret = Builder::new();
            let mut last = Duration::from_millis(0);

            for packet in packets {
                match packet.direction() {
                    Direction::Read => {
                        let wait = packet.elapsed() - last;

                        ret.wait(wait);
                        ret.read(packet.data());
                    }
                    Direction::Write => {
                        ret.write(packet.data());
                    }
                }

                last = packet.elapsed();
            }

            ret
        }
    }
}
