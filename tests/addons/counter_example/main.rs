//! Synthetic pipes only. No board, packages, files, network or provider access.
mod counter;

use anyhow::{ensure, Result};
use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

fn run() -> Result<()> {
    let mut counter = counter::Counter::default();
    let expect_done = std::env::args().nth(1).as_deref() == Some("--expect-done");
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    while !counter.stopped {
        let mut frame = Vec::new();
        input.by_ref().take(65536).read_until(b'\n', &mut frame)?;
        ensure!(frame.last() == Some(&b'\n'), "incomplete frame");
        let replies = counter.receive(&serde_json::from_slice(&frame)?)?;
        // Only acknowledge the fixture's shutdown after processing the update.
        if counter.stopped && expect_done {
            ensure!(counter.counts() == [0, 0, 0, 0, 0, 1], "wrong final counts");
        }
        for reply in replies {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
        }
        output.flush()?;
    }
    Ok(())
}

fn main() -> ExitCode {
    if run().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
