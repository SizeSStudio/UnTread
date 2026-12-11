//! Starting child processes that may have just been written to disk.
//!
//! Linux refuses to `exec` a file that some process still holds open for writing (`ETXTBSY`). Right after we write
//! an executable (the new `ut-deploy` we just installed, or a test's stand-in `curl`), another thread's `fork` may
//! still hold an inherited write descriptor until its child calls `exec`. That window is microseconds wide and closes
//! by itself, so a short retry is the standard fix; any other error is returned at once.

use std::io;
use std::process::{Command, ExitStatus, Output};
use std::thread::sleep;
use std::time::Duration;

/// `ETXTBSY` on Linux and the BSDs (macOS included).
const ETXTBSY: i32 = 26;
const TRIES: u32 = 6;

fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut wait = Duration::from_millis(10);
    for _ in 1..TRIES {
        match f() {
            Err(e) if e.raw_os_error() == Some(ETXTBSY) => {
                sleep(wait);
                wait *= 2;
            }
            other => return other,
        }
    }
    f()
}

/// [`Command::output`], retried while the program is briefly busy.
pub(crate) fn output(cmd: &mut Command) -> io::Result<Output> {
    retry(|| cmd.output())
}

/// [`Command::status`], retried while the program is briefly busy.
pub(crate) fn status(cmd: &mut Command) -> io::Result<ExitStatus> {
    retry(|| cmd.status())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn retries_only_text_file_busy() {
        let n = Cell::new(0);
        let r = retry(|| {
            n.set(n.get() + 1);
            if n.get() < 3 {
                Err(io::Error::from_raw_os_error(ETXTBSY))
            } else {
                Ok(n.get())
            }
        });
        assert_eq!(r.unwrap(), 3);

        let n = Cell::new(0);
        let r: io::Result<()> = retry(|| {
            n.set(n.get() + 1);
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert!(r.is_err());
        assert_eq!(n.get(), 1, "other errors are not retried");

        let n = Cell::new(0);
        let r: io::Result<()> = retry(|| {
            n.set(n.get() + 1);
            Err(io::Error::from_raw_os_error(ETXTBSY))
        });
        assert!(r.is_err());
        assert_eq!(n.get(), TRIES, "gives up after a bounded number of tries");
    }
}
