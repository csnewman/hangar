//! What git writes to its error stream: the progress of a clone or fetch,
//! and why one failed.

use std::sync::LazyLock;

use regex::Regex;

/// A line of git's progress: "Receiving objects:  45% (1234/2742)", the
/// remote's own counting ("remote: Compressing objects: ...") and Git LFS's
/// downloads as files are checked out ("Filtering content: ...") among them.
static PROGRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:remote: )?(Counting objects|Compressing objects|Receiving objects|Resolving deltas|Updating files|Filtering content):\s+\d+% \((\d+)/(\d+)\)",
    )
    .unwrap()
});

/// What git adds after the cause of a failed fetch, the same whatever the
/// cause was.
static ADVICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(Please make sure you have the correct access rights|and the repository exists\.|fatal: Could not read from remote repository\.)$",
    )
    .unwrap()
});

/// git's output in lines. Progress rewrites its line with carriage returns,
/// so those end lines too.
fn lines(output: &str) -> impl DoubleEndedIterator<Item = &str> {
    output.split(['\r', '\n']).filter(|l| !l.is_empty())
}

/// The last progress line in output, as far as it goes: its stage
/// ("Receiving objects"), and how many of how many are done.
pub fn progress(output: &str) -> Option<(String, i64, i64)> {
    lines(output).rev().find_map(|l| {
        let g = PROGRESS.captures(l.trim())?;
        Some((
            g[1].to_string(),
            g[2].parse().unwrap_or(0),
            g[3].parse().unwrap_or(0),
        ))
    })
}

/// git's output as it comes, made into the lines it finishes: each the
/// last state of a line its progress rewrote, so a stage that took a
/// thousand updates is one line, "Receiving objects: 100% (...), done.".
#[derive(Debug, Default)]
pub struct Lines {
    partial: String,
}

impl Lines {
    /// Takes more of the output; the lines it finishes.
    pub fn feed(&mut self, more: &str) -> Vec<String> {
        self.partial.push_str(more);
        let mut out = Vec::new();
        while let Some(i) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=i).collect();
            if let Some(l) = line.split('\r').map(str::trim).rfind(|l| !l.is_empty()) {
                out.push(l.to_string());
            }
        }
        // Of a line still being rewritten, the latest whole state and what
        // follows it are all that is kept.
        if let Some(last) = self.partial.rfind('\r')
            && let Some(prev) = self.partial[..last].rfind('\r')
        {
            self.partial.drain(..=prev);
        }
        out
    }

    /// The line being written: the latest whole state of one progress
    /// rewrites, else as far as it has got.
    pub fn pending(&self) -> &str {
        let whole = match self.partial.rfind('\r') {
            Some(i) => &self.partial[..i],
            None => &self.partial,
        };
        lines(whole).next_back().unwrap_or_default()
    }
}

/// The line of output that says why git failed: the last one that is
/// neither progress, nor what it was doing, nor its closing advice.
pub fn failure(output: &str) -> String {
    lines(output)
        .rev()
        .map(str::trim)
        .find(|l| {
            !l.is_empty()
                && !ADVICE.is_match(l)
                && !PROGRESS.is_match(l)
                && !l.starts_with("Cloning into")
        })
        .unwrap_or("no output")
        .to_string()
}
