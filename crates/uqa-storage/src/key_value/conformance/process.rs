//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Process lifetime for native storage recovery checks.

use std::{
    io::{self, Write},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
};

/// A storage owner that waits for parent commands at a publication boundary.
/// `Child::wait` closes attached stdin before waiting. Keep the pipe separately
/// so EOF cannot let the owner unwind and release resources before the kill.
pub struct ProcessPeer {
    child: Child,
    input: ChildStdin,
}

impl ProcessPeer {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = child.stdin.take().expect("piped input");
        Ok(Self { child, input })
    }

    pub fn take_output(&mut self) -> ChildStdout {
        self.child.stdout.take().expect("piped output")
    }

    pub fn send(&mut self, command: &str) -> io::Result<()> {
        writeln!(self.input, "{command}")?;
        self.input.flush()
    }

    /// Wait after requesting a cooperative exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    /// Reject a normal exit or a test panic even when it has a failure status.
    pub fn crash(&mut self) -> io::Result<()> {
        self.child.kill()?;
        let status = self.child.wait()?;
        #[cfg(unix)]
        let killed = std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL);
        // The Windows implementation of Child::kill uses TerminateProcess with exit code 1.
        #[cfg(windows)]
        let killed = status.code() == Some(1);
        if !killed {
            return Err(io::Error::other(format!(
                "storage owner exited before termination: {status}"
            )));
        }
        Ok(())
    }
}

impl Drop for ProcessPeer {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
