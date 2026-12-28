//! A short launcher invocation for a Project that fills no Slot: an Errand.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::launch::{self, Credentials, Host, Project, Report, Run, Signaller};
use crate::state_root;

/// How a replacement treats an Errand that is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replacement {
    EndsEarly,
    WaitsFor,
}

/// What reading one launcher Report amounts to.
#[derive(Debug, Clone, PartialEq)]
pub enum Read<M> {
    /// Ends the Errand.
    Answer(M),
    /// Sent to whoever started the Errand while it is still out.
    Before(M),
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Started,
    AlreadyOut,
}

pub trait Errand {
    /// What the Errand sends to whoever started it.
    type Message: Send + 'static;
    /// Names the kept log `katabatic-{LOG}-{nanos}-{sequence}.log` and the Errand's in-flight set.
    const LOG: &'static str;
    const REPLACEMENT: Replacement;
    fn args(&self) -> Vec<String>;
    /// Directories appended to the launcher's `PATH`, after its own.
    fn path_tail(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Reads one launcher Report; `output` is the kept log's path. `&self` lets an answer depend on
    /// what the Errand itself knows, such as when it started.
    fn read(&self, report: Report, output: &Path) -> Read<Self::Message>;
}

/// The in-flight Errands by kind and Project, so a Project's kinds run alongside one another.
/// The handle is there once the launcher has started.
type Running = Arc<Mutex<BTreeMap<(&'static str, String), (Replacement, Option<Signaller>)>>>;

/// Clears an Errand's in-flight entry when dropped, so no path (an `Err` from `launch::start`, a
/// panicking forwarder) can leave it stuck.
struct InFlight {
    running: Running,
    key: (&'static str, String),
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.key);
    }
}

#[derive(Default)]
pub struct Errands {
    running: Running,
    /// Keeps names unique when the wall clock repeats a stamp (it can step back) onto a kept file.
    sequence: u64,
    out: usize,
}

impl Errands {
    pub fn start<E: Errand + Send + 'static>(
        &mut self,
        errand: E,
        host: &Host,
        project: &Project,
        time_limit: Duration,
        credentials: Credentials,
        messages: Sender<E::Message>,
    ) -> io::Result<Started> {
        self.start_with(
            errand,
            host,
            project,
            time_limit,
            Some(credentials),
            messages,
        )
    }

    /// Starts with no credentials and no Secrets file read, so a Project missing credentials is
    /// never Held; see `launch::start_with`.
    pub fn start_uncredentialed<E: Errand + Send + 'static>(
        &mut self,
        errand: E,
        host: &Host,
        project: &Project,
        time_limit: Duration,
        messages: Sender<E::Message>,
    ) -> io::Result<Started> {
        self.start_with(errand, host, project, time_limit, None, messages)
    }

    fn start_with<E: Errand + Send + 'static>(
        &mut self,
        errand: E,
        host: &Host,
        project: &Project,
        time_limit: Duration,
        credentials: Option<Credentials>,
        messages: Sender<E::Message>,
    ) -> io::Result<Started> {
        let key = (E::LOG, project.name.clone());
        match self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key.clone())
        {
            Entry::Occupied(_) => return Ok(Started::AlreadyOut),
            Entry::Vacant(slot) => slot.insert((E::REPLACEMENT, None)),
        };
        let in_flight = InFlight {
            running: Arc::clone(&self.running),
            key: key.clone(),
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let sequence = self.sequence;
        self.sequence += 1;
        let output = format!("katabatic-{}-{nanos}-{sequence}.log", E::LOG);
        let path = state_root::project_dir(&host.state_root, &project.name).join(&output);
        let (tx, rx) = mpsc::channel();
        let started = launch::start_with(
            host,
            project,
            Run {
                args: errand.args(),
                time_limit,
                output: Some(output),
                env: BTreeMap::new(),
                report_pipe: None,
            },
            credentials,
            &errand.path_tail(),
            tx,
        );
        let signaller = match started {
            Ok(signaller) => signaller,
            Err(error) => {
                // The directory may already be created and stamped; the core must still hear it.
                for report in rx.try_iter() {
                    if let Read::Before(message) = errand.read(report, &path) {
                        let _ = messages.send(message);
                    }
                }
                return Err(error);
            }
        };
        // Absent when the launcher was already reaped and the entry cleared.
        if let Some((_, slot)) = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&key)
        {
            *slot = Some(signaller);
        }
        thread::spawn(move || {
            for report in rx {
                match errand.read(report, &path) {
                    Read::Before(message) => {
                        let _ = messages.send(message);
                    }
                    Read::Nothing => {}
                    Read::Answer(message) => {
                        // Before the send, so a core that starts again on an Answer is never refused.
                        drop(in_flight);
                        let _ = messages.send(message);
                        return;
                    }
                }
            }
        });
        self.out += 1;
        Ok(Started::Started)
    }

    /// The caller has heard one Errand's Answer.
    pub fn heard(&mut self) {
        self.out = self.out.saturating_sub(1);
    }

    /// Errands started whose Answer has not yet been heard.
    pub fn out(&self) -> usize {
        self.out
    }

    /// Ends every Errand still running whose kind declares `EndsEarly`, launcher and process
    /// group, as its time limit would. Each is still reaped and still answers.
    pub fn end_early(&self) {
        for (replacement, signaller) in self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
        {
            if let (Replacement::EndsEarly, Some(signaller)) = (replacement, signaller) {
                signaller.end_group();
            }
        }
    }
}
