//! Standard output that survives a closed pipe. Rust ignores SIGPIPE, so `println!` panics with
//! "failed printing to stdout" when the reader is gone (`rack mode show | grep -q ...` under
//! `set -o pipefail`). `out!` and `outln!` take its place: a broken pipe ends the process quietly
//! with status 0 (the reader chose to stop reading, which is no failure of ours, and a nonzero
//! status would fail the pipeline under `pipefail`); any other write error is reported on stderr
//! and ends it with status 1, as `println!`'s panic did.

use std::fmt::Arguments;
use std::io::{ErrorKind, Write};

/// Writes `args` (and a newline when `newline`) to stdout. Do not call it directly: use `out!`
/// and `outln!`.
pub fn write_stdout(args: Arguments<'_>, newline: bool) {
    let mut stdout = std::io::stdout().lock();
    let result = stdout
        .write_fmt(args)
        .and_then(|()| if newline { stdout.write_all(b"\n") } else { Ok(()) });
    if let Err(e) = result {
        finish_after(&e);
    }
}

/// Ends the process after a failed write to stdout: quietly for a closed pipe, loudly otherwise.
fn finish_after(e: &std::io::Error) -> ! {
    if e.kind() == ErrorKind::BrokenPipe {
        std::process::exit(0);
    }
    eprintln!("rack: cannot write to stdout: {e}");
    std::process::exit(1);
}

/// `print!` that exits quietly when stdout is a closed pipe.
#[macro_export]
macro_rules! out {
    ($($arg:tt)*) => { $crate::out::write_stdout(format_args!($($arg)*), false) };
}

/// `println!` that exits quietly when stdout is a closed pipe.
#[macro_export]
macro_rules! outln {
    () => { $crate::out::write_stdout(format_args!(""), true) };
    ($($arg:tt)*) => { $crate::out::write_stdout(format_args!($($arg)*), true) };
}
