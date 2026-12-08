use std::{
  collections::VecDeque,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
  },
};

use super::scoped_dispatch::Ticket;
use crate::{DispatchFn, Error, Result};

pub(super) enum Task {
  Async(Box<DispatchFn>),
  Scoped(Ticket),
}

impl Task {
  pub(super) fn run(self) {
    match self {
      Self::Async(f) => f(),
      Self::Scoped(ticket) => ticket.run(),
    }
  }
}

/// Each published task has its own posted wake. One wake claims at most
/// one FIFO entry, including during a nested Win32 message pump.
pub(super) struct DispatchQueue {
  pending: Mutex<VecDeque<Task>>,
  stopped: Arc<AtomicBool>,
}

impl DispatchQueue {
  pub(super) fn new(stopped: Arc<AtomicBool>) -> Self {
    Self {
      pending: Mutex::default(),
      stopped,
    }
  }

  pub(super) fn is_closed(&self) -> bool {
    self.stopped.load(Ordering::Acquire)
  }

  pub(super) fn push_async(
    &self,
    task: Box<DispatchFn>,
    post: impl FnOnce() -> Result<()>,
  ) -> Result<()> {
    self.push(Task::Async(task), post)
  }

  pub(super) fn push(
    &self,
    task: Task,
    post: impl FnOnce() -> Result<()>,
  ) -> Result<()> {
    let mut pending = self.pending.lock().unwrap();
    if self.is_closed() {
      return Err(Error::EventLoopStopped);
    }
    // PostMessageW does not call the window procedure synchronously.
    // Hold the admission lock until published: an older wake cannot
    // claim a task whose post failed. The task drops after the guard.
    post()?;
    pending.push_back(task);
    Ok(())
  }

  pub(super) fn take(&self) -> Option<Task> {
    let mut pending = self.pending.lock().unwrap();
    if self.is_closed() {
      None
    } else {
      pending.pop_front()
    }
  }

  /// On a failed stop notification leave the loop open for retry.
  /// Destruction and `WM_QUIT` close it without needing a notification.
  pub(super) fn close(
    &self,
    notify: impl FnOnce() -> Result<()>,
  ) -> Result<()> {
    let pending = self.pending.lock().unwrap();
    if self.is_closed() {
      return Ok(());
    }
    notify()?;
    self.stopped.store(true, Ordering::Release);
    for task in &*pending {
      if let Task::Scoped(ticket) = task {
        ticket.cancel();
      }
    }
    Ok(())
  }

  /// Only the owner of the window releases accepted, unstarted captures.
  pub(super) fn finish_on_owner(&self) {
    self.close(|| Ok(())).expect("infallible local close");
    let retired = std::mem::take(&mut *self.pending.lock().unwrap());
    drop(retired);
  }
}

#[cfg(test)]
#[path = "a04_queue_tests.rs"]
mod a04_queue_tests;
