use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
trait TimedSink {
    fn write_for(&mut self, bytes: &[u8], remaining: Duration) -> io::Result<usize>;
}
struct Budget<W, N> {
    sink: W,
    now: N,
    deadline: Instant,
}
impl<W, N: FnMut() -> Instant> Budget<W, N> {
    fn remaining(&mut self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since((self.now)())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "TLS operation deadline exceeded")
            })
    }
}
impl<W: TimedSink, N: FnMut() -> Instant> Write for Budget<W, N> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let remaining = self.remaining()?;
        let n = self.sink.write_for(bytes, remaining)?;
        if n == 0 || n > bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.remaining()?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.remaining().map(|_| ())
    }
}
struct Socket<'a> {
    stream: &'a TcpStream,
    read: Option<Duration>,
    write: Option<Duration>,
    cap: Duration,
}
impl TimedSink for Socket<'_> {
    fn write_for(&mut self, bytes: &[u8], remaining: Duration) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(remaining.min(self.cap)))?;
        self.stream.write(bytes)
    }
}
impl Drop for Socket<'_> {
    fn drop(&mut self) {
        let _ = self.stream.set_read_timeout(self.read);
        let _ = self.stream.set_write_timeout(self.write);
    }
}
pub struct SocketDeadline<'a>(Budget<Socket<'a>, fn() -> Instant>);
impl<'a> SocketDeadline<'a> {
    pub fn until(
        stream: &'a TcpStream,
        deadline: Instant,
        write_cap: Duration,
    ) -> io::Result<Self> {
        let socket = Socket {
            stream,
            read: stream.read_timeout()?,
            write: stream.write_timeout()?,
            cap: write_cap,
        };
        Ok(Self(Budget {
            sink: socket,
            now: Instant::now,
            deadline,
        }))
    }
}
impl SocketDeadline<'_> {
    fn close_on_error<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if result.is_err() {
            let _ = self.0.sink.stream.shutdown(std::net::Shutdown::Both);
        }
        result
    }
}
impl Write for SocketDeadline<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = self.0.write(bytes);
        self.close_on_error(result)
    }
    fn flush(&mut self) -> io::Result<()> {
        let result = self.0.flush();
        self.close_on_error(result)
    }
}
impl Read for SocketDeadline<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let result = (|| {
            let remaining = self.0.remaining()?;
            self.0.sink.stream.set_read_timeout(Some(remaining))?;
            let n = self.0.sink.stream.read(bytes)?;
            self.0.remaining()?;
            Ok(n)
        })();
        self.close_on_error(result)
    }
}
