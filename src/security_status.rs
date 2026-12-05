use crate::GRANTS_PATH;
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use viewkit::prelude::State;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SecuritySummary {
    pub trust: Option<bool>,
    pub revocations: Option<bool>,
    pub grants: Option<usize>,
    pub events: Option<usize>,
}

impl SecuritySummary {
    fn read() -> Self {
        Self {
            trust: any_snapshot(
                "/var/lib/certificate/trust-a.json",
                "/var/lib/certificate/trust-b.json",
            ),
            revocations: any_snapshot(
                "/var/lib/certificate/revocations-a.json",
                "/var/lib/certificate/revocations-b.json",
            ),
            grants: count_file(GRANTS_PATH, false),
            events: count_file("/var/log/audit.log", true),
        }
    }
}

fn any_snapshot(first: &str, second: &str) -> Option<bool> {
    let states = [first, second].map(|path| Path::new(path).try_exists());
    if states.iter().any(|state| matches!(state, Ok(true))) {
        Some(true)
    } else if states.iter().all(Result::is_ok) {
        Some(false)
    } else {
        None
    }
}

fn count_file(path: &str, include_empty: bool) -> Option<usize> {
    match File::open(path) {
        Ok(file) => count_lines(BufReader::new(file), include_empty).ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(0),
        Err(_) => None,
    }
}

fn count_lines(reader: impl BufRead, include_empty: bool) -> io::Result<usize> {
    reader.lines().try_fold(0, |count, line| {
        line.map(|line| count + usize::from(include_empty || !line.is_empty()))
    })
}

struct Inner {
    summary: State<Option<SecuritySummary>>,
    receiver: RefCell<Option<Receiver<SecuritySummary>>>,
}

#[derive(Clone)]
pub(super) struct SecurityStatus(Rc<Inner>);

impl SecurityStatus {
    pub fn new() -> Self {
        Self(Rc::new(Inner {
            summary: State::new(None),
            receiver: RefCell::new(None),
        }))
    }

    pub fn refresh(&self) {
        self.poll();
        self.refresh_with(SecuritySummary::read);
    }

    fn refresh_with(&self, read: impl FnOnce() -> SecuritySummary + Send + 'static) {
        if self.0.receiver.borrow().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.0.summary.set_if_changed(None);
        if std::thread::Builder::new()
            .name("settings-security".into())
            .spawn(move || {
                let _ = sender.send(read());
            })
            .is_ok()
        {
            *self.0.receiver.borrow_mut() = Some(receiver);
        } else {
            self.0.summary.set(Some(SecuritySummary::default()));
        }
    }

    pub fn snapshot(&self) -> Option<SecuritySummary> {
        self.0.summary.get()
    }

    /// Accept completed reads on the UI thread. A pending read needs another frame.
    pub fn poll(&self) -> bool {
        let response = self.0.receiver.borrow().as_ref().map(Receiver::try_recv);
        let summary = match response {
            Some(Ok(summary)) => summary,
            Some(Err(TryRecvError::Disconnected)) => SecuritySummary::default(),
            Some(Err(TryRecvError::Empty)) => return true,
            None => return false,
        };
        self.0.receiver.borrow_mut().take();
        self.0.summary.set(Some(summary));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn security_reads_finish_without_blocking_the_view() {
        let status = SecurityStatus::new();
        let (release, blocked) = mpsc::channel();
        status.refresh_with(move || {
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            SecuritySummary {
                grants: Some(2),
                events: Some(12),
                ..Default::default()
            }
        });
        assert!(status.poll());
        assert!(status.snapshot().is_none());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while status.poll() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let summary = status.snapshot().unwrap();
        assert_eq!(summary.grants, Some(2));
        assert_eq!(summary.events, Some(12));
        assert_eq!(summary.trust, None);
    }

    #[test]
    fn security_counts_stream_lines_and_preserve_blank_entry_semantics() {
        let input = "first\r\n\r\nsecond\n\n".as_bytes();
        assert_eq!(count_lines(input, false).unwrap(), 2);
        assert_eq!(count_lines(input, true).unwrap(), 4);
        assert!(count_lines(&[0xff][..], true).is_err());
    }
}
