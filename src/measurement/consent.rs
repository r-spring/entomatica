//! What the user allowed, and the one decision that every read goes through.

use super::Provider;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(super) const PHRASE: &str = "START MEASURING";
const KEEP_DAYS: [u32; 4] = [0, 7, 30, 90];

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Grant {
    pub(crate) providers: Vec<Provider>,
    /// Transcript lines may enter this process. Their text is never kept.
    pub(crate) transcripts: bool,
    pub(crate) starts_counted: bool,
    pub(crate) unreviewed: bool,
    /// 0 keeps nothing.
    pub(crate) keep_days: u32,
}

/// The state of things at the moment of one read.
#[derive(Clone, Copy, Debug)]
pub(super) struct Asking {
    pub(super) is_running: bool,
    pub(super) is_trusted: bool,
    /// The user's start is still the newest one.
    pub(super) is_current: bool,
    pub(super) is_chosen: bool,
    pub(super) needs_transcript: bool,
    pub(super) may_read_transcripts: bool,
}

/// Nothing is read unless every condition holds.
#[must_use]
pub(super) const fn may_read(asking: Asking) -> bool {
    asking.is_running
        && asking.is_trusted
        && asking.is_current
        && asking.is_chosen
        && (!asking.needs_transcript || asking.may_read_transcripts)
}

impl Grant {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(!self.providers.is_empty(), "Name each provider to measure with --provider codex|claude|antigravity|grok");
        ensure!(KEEP_DAYS.contains(&self.keep_days), "Use --keep 7, 30 or 90, or leave it out to keep nothing");
        for provider in &self.providers {
            ensure!(
                self.transcripts || !provider.needs_transcript(),
                "The usage figures of {} are lines in the session's transcript. Allow that with --read-transcripts",
                provider.name()
            );
        }
        Ok(())
    }

    pub(super) fn allows(&self, provider: Provider) -> bool {
        self.providers.contains(&provider)
    }

    /// The whole of what the user agrees to.
    pub(super) fn told(&self, project: &Path) -> String {
        let mut lines = vec![
            format!("Measure this board: {}", project.display()),
            String::new(),
            "Reads, only for sessions that this board runs from now on:".to_owned(),
        ];
        lines.extend(self.providers.iter().map(|provider| format!("  {}: {}", provider.name(), provider.access())));
        lines.push("  the board: states, attempts, parents, settings, checks, limits and your verdicts. No titles or prompts".to_owned());
        if self.transcripts {
            lines.push("  Transcript lines pass through this process to find the numbers. No text of them is kept.".to_owned());
        }
        lines.extend([
            String::new(),
            "Records: token counts, times, model and effort names, versions, checks, verdicts, interruptions and gaps,".to_owned(),
            "  under random identities. See  entomatica measure fields".to_owned(),
            match self.keep_days {
                0 => "Keeps: nothing. The summary is shown here when it stops.".to_owned(),
                days => format!("Keeps: on this computer, for your user only, {days} days. Old days are deleted when measurement next starts or is looked at."),
            },
            "Sends: nothing. No model is called, and no add-on gets any of it.".to_owned(),
            if self.starts_counted {
                "Counts: every start of a task with these providers on this board, to say how many were measured.".to_owned()
            } else {
                "Counts: no starts, so how much of the board's work was measured stays unknown.".to_owned()
            },
            if self.unreviewed {
                "Includes readings from provider versions that nobody has reviewed. They are marked.".to_owned()
            } else {
                "Sets aside readings from provider versions that nobody has reviewed, and all of Antigravity's and Grok's.".to_owned()
            },
            "Stop it at any time with Ctrl+C here, or  entomatica measure stop".to_owned(),
            String::new(),
            format!("Type {PHRASE} to agree."),
        ]);
        lines.join("\n")
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn nothing_is_read_without_each_condition() {
        let asking = Asking {
            is_running: kani::any(),
            is_trusted: kani::any(),
            is_current: kani::any(),
            is_chosen: kani::any(),
            needs_transcript: kani::any(),
            may_read_transcripts: kani::any(),
        };
        let is_refused = !asking.is_running || !asking.is_trusted || !asking.is_current || !asking.is_chosen
            || (asking.needs_transcript && !asking.may_read_transcripts);
        assert!(may_read(asking) != is_refused);
    }
}
