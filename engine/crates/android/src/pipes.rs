//! For programs that stay loaded: they must not hold on to the pipes of other programs.

use std::process::Command;

/// Call this for a program that keeps running beside others. A Mac cannot make a pipe that is closed to new programs
/// from the start: there is a moment between the two. A program started in that moment gets the pipe as well, and
/// whoever reads from it waits for an end that comes only when that program stops. So a compiler that has long
/// finished would hang the build. Linux makes such pipes in one step.
pub fn own_pipes_only(command: &mut Command) -> &mut Command {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: between fork and exec only calls that are allowed there are made, and nothing is allocated.
        // The files are not closed but marked, because Rust still needs one of them to report that exec failed.
        unsafe {
            command.pre_exec(|| {
                for file in 3..getdtablesize().min(1 << 16) {
                    fcntl(file, F_SETFD, FD_CLOEXEC);
                }
                Ok(())
            });
        }
    }
    command
}

#[cfg(target_os = "macos")]
const F_SETFD: i32 = 2;
#[cfg(target_os = "macos")]
const FD_CLOEXEC: i32 = 1;
#[cfg(target_os = "macos")]
extern "C" {
    fn fcntl(file: i32, command: i32, ...) -> i32;
    fn getdtablesize() -> i32;
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    /// How long the reader of a pipe waits when `sleep` was started while the pipe was still open to new programs.
    fn wait(start: impl Fn(&mut Command) -> &mut Command) -> Duration {
        let (mut from, to) = std::io::pipe().unwrap();
        unsafe { assert_eq!(fcntl(to.as_raw_fd(), F_SETFD, 0), 0) };
        let mut child = start(Command::new("sleep").arg("2")).spawn().unwrap();
        drop(to);
        let begin = Instant::now();
        from.read_to_end(&mut Vec::new()).unwrap();
        let waited = begin.elapsed();
        let _ = child.kill();
        child.wait().unwrap();
        waited
    }

    #[test]
    fn a_program_that_stays_does_not_hold_pipes_of_others() {
        assert!(wait(|c| c) > Duration::from_secs(1), "the pipe is not inherited, so this test shows nothing");
        assert!(wait(own_pipes_only) < Duration::from_secs(1));
    }

    #[test]
    fn a_missing_program_is_still_reported() {
        assert!(own_pipes_only(&mut Command::new("/no/such/program")).spawn().is_err());
    }
}
