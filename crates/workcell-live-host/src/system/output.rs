//! A child's stdout: inherited, captured up to a limit, or shown and saved.

use std::fs::File;
use std::io::{self, PipeReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::Sender;

use super::Event;
use crate::runner::{Cmd, Stdout};

/// What there is to read of a child's output.
pub(super) enum Sink<'a> {
    /// Nothing: the child writes to our stdout itself.
    Inherit,
    Capture {
        from: Option<ChildStdout>,
        limit: usize,
    },
    /// Its stdout and stderr, in one pipe.
    Save { from: PipeReader, file: &'a File },
}

/// What came of the reading.
#[derive(Default)]
pub(super) struct Output {
    pub(super) stdout: Vec<u8>,
    /// The limit, if the child printed more.
    pub(super) over: Option<usize>,
    /// Why the saved file is incomplete.
    pub(super) unsaved: Option<io::Error>,
}

/// Starts `cmd` in a process group of its own. Its `Command` holds our copies of the pipe's
/// write end and is gone on return: until then, the reader would see no end.
pub(super) fn start(cmd: &Cmd) -> io::Result<(Child, Sink<'_>)> {
    let mut command = Command::new(cmd.get_program());
    command
        .args(cmd.get_args())
        .process_group(0)
        .stdin(if cmd.get_stdin().is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    Ok(match cmd.get_stdout() {
        Stdout::Show => (command.spawn()?, Sink::Inherit),
        &Stdout::Capture { limit } => {
            let mut child = command.stdout(Stdio::piped()).spawn()?;
            let from = child.stdout.take();
            (child, Sink::Capture { from, limit })
        }
        Stdout::Save(file) => {
            let (from, to) = io::pipe()?;
            command.stderr(to.try_clone()?).stdout(to);
            (command.spawn()?, Sink::Save { from, file })
        }
    })
}

impl Sink<'_> {
    /// Reads to the end. At one byte over the limit it drops what it has, sends
    /// [`Event::Overflow`] and reads on, keeping nothing. The pipe stays open: a child that dies
    /// of SIGPIPE before the SIGTERM, such as the docker CLI, would not forward it.
    pub(super) fn drain(self, events: &Sender<Event>) -> io::Result<Output> {
        let mut output = Output::default();
        match self {
            Self::Inherit | Self::Capture { from: None, .. } => {}
            Self::Capture {
                from: Some(mut from),
                limit,
            } => {
                let most = u64::try_from(limit).map_or(u64::MAX, |l| l.saturating_add(1));
                (&mut from).take(most).read_to_end(&mut output.stdout)?;
                if output.stdout.len() > limit {
                    output.stdout = Vec::new();
                    output.over = Some(limit);
                    // The send cannot fail: the receiver outlives the reader's thread.
                    let _ = events.send(Event::Overflow);
                    // The end comes: the SIGTERM, and SIGKILL after the grace, see to it.
                    io::copy(&mut from, &mut io::sink())?;
                }
            }
            Self::Save { from, file } => output.unsaved = tee(from, file, io::stdout())?,
        }
        Ok(output)
    }
}

/// Copies `from` to `file` and to `shown`, chunk by chunk. A failure of `shown` is ignored, as
/// the terminal may be gone. After a failure of `file` it goes on reading and showing, and
/// returns that first error.
fn tee(
    mut from: impl Read,
    mut file: impl Write,
    mut shown: impl Write,
) -> io::Result<Option<io::Error>> {
    let mut buffer = [0; 8192];
    let mut unsaved = None;
    loop {
        let chunk = match from.read(&mut buffer) {
            Ok(0) => return Ok(unsaved),
            Ok(read) => &buffer[..read],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if unsaved.is_none() {
            unsaved = file.write_all(chunk).and_then(|()| file.flush()).err();
        }
        let _ = shown.write_all(chunk).and_then(|()| shown.flush());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails every write, each time with the number of the call.
    #[derive(Default)]
    struct Broken(usize);

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(io::Error::other(format!("write {}", self.0)))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Two reads, so two chunks.
    fn two_chunks() -> impl Read {
        b"one ".chain(&b"two"[..])
    }

    #[test]
    fn a_failing_shown_side_still_saves_all() {
        let mut file = Vec::new();
        let unsaved = tee(two_chunks(), &mut file, Broken::default()).unwrap();
        assert!(unsaved.is_none());
        assert_eq!(file, b"one two");
    }

    #[test]
    fn a_failing_file_still_shows_all_and_gives_the_first_error() {
        let mut shown = Vec::new();
        let unsaved = tee(two_chunks(), Broken::default(), &mut shown).unwrap();
        assert_eq!(unsaved.unwrap().to_string(), "write 1");
        assert_eq!(shown, b"one two");
    }
}
