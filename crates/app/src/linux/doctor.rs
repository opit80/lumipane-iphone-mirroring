//! Read-only diagnostics, before logging, the instance lock or UI startup.
//!
//! Each probe runs in a disposable copy of this executable. A shared wall-clock
//! deadline also bounds native libraries that cannot cancel a blocking call.
//! Killing the probe's process group reaps external tools as well; the parent
//! never initializes a graphics driver, audio stream or device session.

mod checks;
mod native;

use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PROBE_ENV: &str = "LUMIPANE_INTERNAL_DOCTOR_PROBE";
const BUDGET: Duration = Duration::from_millis(2600);
const OUTPUT_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Warning,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "[ OK ]",
            Self::Warning => "[UYARI]",
            Self::Error => "[HATA]",
        }
    }
}

#[derive(Debug)]
struct Finding {
    level: Level,
    title: String,
    detail: String,
    action: String,
}

impl Finding {
    fn new(level: Level, title: &str, detail: impl Into<String>, action: &str) -> Self {
        Self {
            level,
            title: title.into(),
            detail: detail.into(),
            action: action.into(),
        }
    }

    fn line(&self) -> String {
        format!(
            "{} {}: {} — {}",
            self.level.label(),
            single_line(&self.title),
            single_line(&self.detail),
            single_line(&self.action)
        )
    }

    fn wire(&self) -> serde_json::Value {
        serde_json::json!([self.level.label(), self.title, self.detail, self.action])
    }
}

fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Summary {
    ok: usize,
    warnings: usize,
    errors: usize,
}

impl Summary {
    fn from_findings(findings: &[Finding]) -> Self {
        let mut summary = Self::default();
        for finding in findings {
            match finding.level {
                Level::Ok => summary.ok += 1,
                Level::Warning => summary.warnings += 1,
                Level::Error => summary.errors += 1,
            }
        }
        summary
    }

    fn exit_code(&self) -> i32 {
        i32::from(self.errors > 0)
    }

    fn line(&self) -> String {
        format!(
            "Summary: {} OK, {} warning(s), {} error(s).",
            self.ok, self.warnings, self.errors
        )
    }
}

struct Probe {
    id: &'static str,
    title: &'static str,
    check: fn() -> anyhow::Result<Vec<Finding>>,
}

struct Worker {
    probe: &'static Probe,
    child: Child,
    output: JoinHandle<io::Result<Vec<u8>>>,
}

impl Worker {
    fn spawn(probe: &'static Probe) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--doctor")
            .env(PROBE_ENV, probe.id)
            .env("TOKIO_WORKER_THREADS", "1")
            .env("MESA_SHADER_CACHE_DISABLE", "true")
            .env("__GL_SHADER_DISK_CACHE", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let output = thread::spawn(move || {
            let mut bytes = Vec::new();
            (&mut stdout).take(OUTPUT_LIMIT).read_to_end(&mut bytes)?;
            // Drain excess data without unbounded allocation or a full pipe.
            io::copy(&mut stdout, &mut io::sink())?;
            Ok(bytes)
        });
        Ok(Self {
            probe,
            child,
            output,
        })
    }

    fn stop(&mut self) {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if let Ok(pid) = i32::try_from(self.child.id()) {
            // SAFETY: process_group(0) made this child's PID its group ID. The
            // child has not been reaped on timeout, so its ID cannot be reused.
            unsafe {
                kill(-pid, 9);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn finish(mut self, deadline: Instant) -> Vec<Finding> {
        let result = loop {
            match self.child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(status)) => break Err(format!("probe exited with {status}")),
                Err(error) => {
                    self.stop();
                    break Err(error.to_string());
                }
                Ok(None) if Instant::now() >= deadline => {
                    self.stop();
                    break Err("timed out (shared 2.6 s budget)".into());
                }
                Ok(None) => thread::sleep(Duration::from_millis(5)),
            }
        };
        let title = self.probe.title;
        let output = self.output.join();
        match result.and_then(|()| {
            let bytes = output
                .map_err(|_| "output reader panicked".to_owned())?
                .map_err(|error| error.to_string())?;
            decode_findings(&bytes).ok_or_else(|| "invalid or truncated probe response".into())
        }) {
            Ok(findings) => findings,
            Err(error) => vec![Finding::new(
                Level::Error,
                title,
                error,
                "Retry in a normal desktop session. Inspect this subsystem if the failure persists",
            )],
        }
    }
}

fn decode_findings(bytes: &[u8]) -> Option<Vec<Finding>> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let rows = value.as_array()?;
    if rows.is_empty() {
        return None;
    }
    rows.iter()
        .map(|row| {
            let fields = row.as_array()?;
            if fields.len() != 4 {
                return None;
            }
            let level = match fields[0].as_str()? {
                "[ OK ]" => Level::Ok,
                "[UYARI]" => Level::Warning,
                "[HATA]" => Level::Error,
                _ => return None,
            };
            Some(Finding::new(
                level,
                fields[1].as_str()?,
                fields[2].as_str()?,
                fields[3].as_str()?,
            ))
        })
        .collect()
}

fn collect() -> Vec<Finding> {
    let deadline = Instant::now() + BUDGET;
    // Start all probes first: a slow GPU must not consume the USB/portal budget.
    let workers: Vec<_> = checks::PROBES
        .iter()
        .map(|probe| (probe, Worker::spawn(probe)))
        .collect();
    workers
        .into_iter()
        .flat_map(|(probe, worker)| match worker {
            Ok(worker) => worker.finish(deadline),
            Err(error) => vec![Finding::new(
                Level::Error,
                probe.title,
                error.to_string(),
                "Check that the Lumipane executable is accessible and process creation is allowed",
            )],
        })
        .collect()
}

/// Print a report and return 1 if any check failed. Does not start the app.
pub fn run() -> i32 {
    if let Ok(id) = std::env::var(PROBE_ENV)
        && let Some(probe) = checks::PROBES.iter().find(|probe| probe.id == id)
    {
        let findings = match std::panic::catch_unwind(|| (probe.check)()) {
            Ok(Ok(findings)) => findings,
            result => vec![Finding::new(
                Level::Error,
                probe.title,
                match result {
                    Ok(Err(error)) => format!("{error:#}"),
                    _ => "probe panicked".into(),
                },
                "Check this subsystem in your desktop session and retry",
            )],
        };
        println!(
            "{}",
            serde_json::Value::Array(findings.iter().map(Finding::wire).collect())
        );
        return 0;
    }
    let findings = collect();
    for finding in &findings {
        println!("{}", finding.line());
    }
    let summary = Summary::from_findings(&findings);
    println!("{}", summary.line());
    summary.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_is_one_line_and_has_recovery_action() {
        let finding = Finding::new(
            Level::Warning,
            "USB\nlist",
            "none\r\n\x1b\t",
            "Unlock\u{2028}phone",
        );
        assert_eq!(finding.line(), "[UYARI] USB list: none     — Unlock phone");
        assert_eq!(
            Finding::new(Level::Ok, "GPU", "available", "None").line(),
            "[ OK ] GPU: available — None"
        );
    }

    #[test]
    fn summary_only_errors_set_failure_exit_code() {
        assert_eq!(Summary::default().exit_code(), 0);
        let mut findings = vec![
            Finding::new(Level::Ok, "a", "b", "c"),
            Finding::new(Level::Warning, "d", "e", "f"),
        ];
        let summary = Summary::from_findings(&findings);
        assert_eq!(
            summary,
            Summary {
                ok: 1,
                warnings: 1,
                errors: 0
            }
        );
        assert_eq!(summary.exit_code(), 0);
        findings.push(Finding::new(Level::Error, "g", "h", "i"));
        let summary = Summary::from_findings(&findings);
        assert_eq!(summary.exit_code(), 1);
        assert_eq!(summary.line(), "Summary: 1 OK, 1 warning(s), 1 error(s).");
    }

    #[test]
    fn child_protocol_rejects_partial_or_invalid_reports() {
        assert!(decode_findings(b"[]").is_none());
        assert!(decode_findings(b"[ [\"bad\",\"x\",\"y\",\"z\"] ]").is_none());
        assert!(decode_findings(b"[[\"[ OK ]\",\"title\"]]").is_none());
        let finding = Finding::new(Level::Error, "USB", "denied", "Check permissions");
        let json = serde_json::to_vec(&vec![finding.wire()]).unwrap();
        assert_eq!(decode_findings(&json).unwrap()[0].line(), finding.line());
    }
}
